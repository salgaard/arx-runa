# Development Setup

This guide walks through a complete first-time setup. Follow all steps in order for your platform before attempting to build or run tests.

---

## Prerequisites

### Windows 10/11

1. **Visual Studio Build Tools** — required by the Rust MSVC toolchain.
   Download [Visual Studio 2022 Build Tools](https://visualstudio.microsoft.com/downloads/#build-tools-for-visual-studio-2022)
   and select the **Desktop development with C++** workload during install.

2. **Rust (MSVC toolchain)**
   ```powershell
   winget install Rustlang.Rustup
   rustup toolchain install stable-x86_64-pc-windows-msvc
   rustup default stable-x86_64-pc-windows-msvc
   rustup target add wasm32-unknown-unknown
   ```

3. **Strawberry Perl** — required at compile time for vendored OpenSSL inside `src-tauri`. This is a build-time dependency only; end users do not need it.
   ```powershell
   winget install StrawberryPerl.StrawberryPerl
   ```
   Restart your terminal after install so `perl` is on `PATH`. Verify: `perl -v`.

4. **Node.js** 22.23.4 or later (24.22.1 or later on version 24) — the Trunk pre-build hook invokes `node` to compile Tailwind CSS v4:
   ```powershell
   winget install OpenJS.NodeJS.LTS
   ```

5. **Trunk** (Leptos/WASM bundler) and the **Tauri CLI**:
   ```powershell
   cargo install trunk --locked
   cargo install tauri-cli --locked
   ```

6. **VS Code** with recommended extensions.
   Open the project — VS Code will prompt you to install from `.vscode/extensions.json`:
   - `rust-lang.rust-analyzer` — language server, inline hints, completions
   - `tauri-apps.tauri-vscode` — Tauri project support

   To debug the backend, also install `ms-vscode.cpptools` (the `cppvsdbg` debugger).

---

### macOS

1. **Xcode Command Line Tools**:
   ```bash
   xcode-select --install
   ```

2. **Rust**:
   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"
   rustup target add wasm32-unknown-unknown
   ```

3. **Node.js** 22.23.4 or later (24.22.1 or later on version 24) — via [Homebrew](https://brew.sh/) or [nvm](https://github.com/nvm-sh/nvm):
   ```bash
   brew install node
   ```

4. **Trunk** and the **Tauri CLI**:
   ```bash
   cargo install trunk --locked
   cargo install tauri-cli --locked
   ```

5. **VS Code** with recommended extensions.
   Open the project — VS Code will prompt you to install from `.vscode/extensions.json`.
   Use `vadimcn.vscode-lldb` for backend debugging. `.vscode/launch.json` only has a debug profile for Windows.

---

### Linux (Debian / Ubuntu)

Tauri requires several system libraries. Install them first:

```bash
sudo apt update
sudo apt install -y \
  build-essential curl git unzip \
  libssl-dev pkg-config \
  libgtk-3-dev libwebkit2gtk-4.1-dev \
  libayatana-appindicator3-dev librsvg2-dev \
  libudev-dev
```

Then:

1. **Rust**:
   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"
   rustup target add wasm32-unknown-unknown
   ```

2. **Node.js** 22.23.4 or later (24.22.1 or later on version 24):
   ```bash
   curl -fsSL https://deb.nodesource.com/setup_lts.x | sudo -E bash -
   sudo apt install -y nodejs
   ```

3. **Trunk** and the **Tauri CLI**:
   ```bash
   cargo install trunk --locked
   cargo install tauri-cli --locked
   ```

4. **VS Code** with recommended extensions.
   Open the project — VS Code will prompt you to install from `.vscode/extensions.json`.

---

## First-time setup after cloning

```bash
npm install
```

Populates `node_modules/` with `tailwindcss` and `@tailwindcss/cli`. Required before the first
`cargo tauri dev` or `cargo tauri build`. `node_modules/` is gitignored.

---

## Rclone sidecar binaries

Arx Runa bundles rclone as a Tauri sidecar for cloud transport. The binaries are **not included
in git** (too large), and the build stops without them. Download the one for your computer:

```bash
node scripts/download-tools.js rclone
```

It puts rclone in `src-tauri/bin/`, with the name that Tauri expects. The CI and the releases use the
same script, so all of them have the same version. Some tests use this rclone, and they fail if it is
another version than the one in `scripts/tools.json`. If that happens after a `git pull`, run the script again.

### Updating a build tool

The versions of rclone, Trunk and the Tauri CLI for the CI and the releases are in `scripts/tools.json`,
with a SHA-256 checksum for each download. A download with another checksum is refused.

1. Change the version and its checksums. They are in the tool's release on GitHub, for rclone in the
   file `SHA256SUMS`.
2. For rclone, run the script, the normal tests and the [tests on the real clouds](#cloud-integration-tests-envtest).
3. Check that the CI passes on all three systems. It makes a release build with the same tools.

`wasm-bindgen`, which Trunk needs, is also in that file, but only with its checksums: its version comes from
`Cargo.lock`. If an update of `Cargo.lock` changes it, the CI stops until the new checksums are there. They
are in its release on GitHub, in the files that end with `.sha256sum`. In the CI and the releases, Trunk runs
offline, so it can't download a tool that isn't in `scripts/tools.json`.

The version of Rust is in `.github/actions/setup-rust/action.yml`.

### How the binary is located at runtime

`rclone_binary_path` (`src-tauri/src/ui/commands_common.rs`) looks next to the running
executable first, then in the app resource directory, then on the system `PATH`. The build copies
the sidecar next to the executable, also for `cargo tauri dev`, so rclone doesn't have to be on
`PATH`. Local vaults work even when rclone is missing; cloud vaults don't.

---

## Cloud integration tests (`.env.test`)

The tests in `src-tauri/src/tests/scenarios_real_cloud.rs` use real clouds, so they need logins.
They are marked `#[ignore]`: a normal `cargo test` doesn't run them, and shows them as "ignored".
With `--ignored` they run, and a missing login is an error that names the variable.

The logins come from a `.env.test` file, which you load before running the tests. This file is
**not in git**. Create it:

```env
ARX_TEST_B2_KEY_ID=
ARX_TEST_B2_APP_KEY=
ARX_TEST_B2_BUCKET=arx-runa-test
ARX_TEST_GDRIVE_CLIENT_ID=
ARX_TEST_GDRIVE_CLIENT_SECRET=
ARX_TEST_GDRIVE_REFRESH_TOKEN=
ARX_TEST_ONEDRIVE_REFRESH_TOKEN=
ARX_TEST_ONEDRIVE_DRIVE_ID=
```

Then run:

```powershell
# Windows
Get-Content .env.test | ForEach-Object {
    if ($_ -match '^([^#=]+)=(.*)$') { [System.Environment]::SetEnvironmentVariable($Matches[1].Trim(), $Matches[2].Trim()) }
}
cargo test -p arx-runa-tauri real_cloud -- --ignored
```

```bash
# macOS / Linux
export $(grep -v '^#' .env.test | xargs)
cargo test -p arx-runa-tauri real_cloud -- --ignored
```

They take about a minute, and use the rclone in `src-tauri/bin`, which is the version of the releases.

### Backblaze B2

1. Log in to [secure.backblaze.com](https://secure.backblaze.com/b2_buckets.htm).
2. Create a bucket named `arx-runa-test` (Private, no server-side encryption).
3. Go to **App Keys** → **Add a New Application Key**. Scope it to that bucket with
   read/write/delete permissions. With such a key, the test of a share says that it was skipped: only
   a key for the whole account may make the key that a receiver gets (issue 98 in
   [Known Issues](../known-issues.md)).
4. Copy the **keyID** → `ARX_TEST_B2_KEY_ID` and the **applicationKey** → `ARX_TEST_B2_APP_KEY`.

### Google Drive

First make a client ID and client secret as described in [Connect Google Drive](google-drive.md)
→ `ARX_TEST_GDRIVE_CLIENT_ID` and `ARX_TEST_GDRIVE_CLIENT_SECRET`.

The refresh token comes from an OAuth flow in rclone. Run the sidecar for your platform (see the
table above) with `config`, for example on Windows:

```powershell
.\src-tauri\bin\rclone-x86_64-pc-windows-msvc.exe config
```

In the interactive config wizard:

1. Choose **n** → new remote. Name it anything (e.g. `gdrive-test`).
2. Choose **Google Drive** from the storage type list.
3. Enter the same client ID and client secret.
4. Follow the browser OAuth flow.
5. When done, open the rclone config file and find the `[gdrive-test]` section:
   - Windows: `%APPDATA%\rclone\rclone.conf`
   - macOS / Linux: `~/.config/rclone/rclone.conf`
6. Copy the `"refresh_token"` value from inside the `token = {...}` JSON → `ARX_TEST_GDRIVE_REFRESH_TOKEN`.

### OneDrive

Repeat the same rclone config flow, choosing **Microsoft OneDrive** as the storage type.
Select the correct drive type (personal OneDrive or business/SharePoint) when prompted.

After the OAuth flow, in `rclone.conf` find the `[onedrive-test]` section and copy:
- `token` → `"refresh_token"` value → `ARX_TEST_ONEDRIVE_REFRESH_TOKEN`
- `drive_id` value → `ARX_TEST_ONEDRIVE_DRIVE_ID`

---

## Cargo workflow

```bash
# Build (without --workspace, only the frontend is built)
cargo build --workspace

# Run full app (frontend + backend)
cargo tauri dev

# Production bundle (needs the updater key, see "Building release installers locally")
cargo tauri build

# Frontend only (Leptos/WASM via Trunk)
trunk serve

# Run tests (without --workspace, only the frontend is tested), see "Tests" below
cargo test --workspace --all-targets --all-features

# Backend tests only
cargo test -p arx-runa-tauri

# Lint
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Format
cargo fmt --all

# Security audit
cargo audit
```

Install `cargo-audit` if not present:

```bash
cargo install cargo-audit
```

---

### Tests

| Type | What it tests | Where | Run it with |
|------|---------------|-------|-------------|
| **Unit** | One function or module | In the source files, in `#[cfg(test)]` | `cargo test --workspace --all-targets --all-features` |
| **Scenario** | A whole flow in the backend, with a mock cloud or a local folder | `src-tauri/src/tests/`, and a few in `src-tauri/tests/*.rs` that only use the public code | The same command |
| **Real cloud** | How a real cloud behaves: Google Drive, OneDrive and Backblaze B2 | `src-tauri/src/tests/scenarios_real_cloud.rs` | `cargo test -p arx-runa-tauri real_cloud -- --ignored`, with [logins](#cloud-integration-tests-envtest) |
| **E2e** | The built app, used through its window | `src-tauri/tests/e2e/specs/` | `npm test` in `src-tauri/tests/e2e`, see [below](#e2e-tests) |

**Use the first type in the table that can show the problem.** The later ones are slower and need more setup.

GitHub runs them for every pull request that changes more than docs or `.claude`, except the tests on the real clouds. The e2e tests only run on Linux there.

### e2e tests

The e2e tests in `src-tauri/tests/e2e/` run the real built app under WebdriverIO + tauri-driver on Windows and Linux. They cover what the user sees in the window, and check that nothing sensitive is left in `localStorage`, `sessionStorage`, the DOM or the URL after the vault locks.

**One-time setup:**

1. Install `tauri-driver`:
   ```bash
   cargo install tauri-driver
   ```

2. Install **Microsoft Edge WebDriver** (Windows only). Use `msedgedriver-tool` to fetch the version that matches your installed Edge automatically:
   ```powershell
   cargo install --git https://github.com/chippers/msedgedriver-tool
   & "$HOME\.cargo\bin\msedgedriver-tool.exe"
   Move-Item -Force msedgedriver.exe "$HOME\.cargo\bin\msedgedriver.exe"
   ```
   If the tests fail to start after an Edge update, run the last two commands again to get the matching driver.

   On Linux, install the WebKit driver instead: `sudo apt install webkit2gtk-driver`. macOS has no driver for the app's window, so the tests can't run there.

3. Install the npm test dependencies:
   ```bash
   cd src-tauri/tests/e2e && npm install
   ```

**Running the tests:**

```bash
# First run: npm test builds the app automatically (cargo tauri build --debug --no-bundle).
# This takes a few minutes. Subsequent runs can skip the build:
cd src-tauri/tests/e2e && npm test

# Skip the build if you already ran `cargo tauri build --debug --no-bundle`:
E2E_SKIP_BUILD=1 npm test             # bash
$env:E2E_SKIP_BUILD=1; npm test       # PowerShell

# Only one file:
npm test -- --spec specs/storage_choice.spec.js
```

### Where test vaults go

- In `cargo test`, each backend test gets its own folder in the system's temporary folder (`arx_runa_unit_test_…`), and removes it when it is done. So the tests can run at the same time, also in several test runs. If you stop a run halfway, its folders stay behind, and you can delete them.
- By default the e2e tests and `run-app.js` set `ARX_RUNA_DATA_DIR` to `target/e2e-data` and delete that folder before and after each run. Keep anything you want to save outside it.
- The [real cloud tests](#cloud-integration-tests-envtest) can leave folders and files in test accounts. Cleanup errors can go unnoticed (issue 129 in [Known Issues](../known-issues.md)).

> **Risk of data loss.** Only use `E2E_RELEASE=1` in a disposable OS profile. Release builds ignore `ARX_RUNA_DATA_DIR`. The tests and `run-app.js` scan the real vault folder and delete any vault named `e2e-test-vault`, `loading-state-test-vault`, `key-file-test-vault` or `files-test-vault`, even before a run starts (issue 152).

> **Important.** Only `cargo tauri build` puts the frontend inside the app. After `cargo test`, a plain `cargo build` or the VS Code debug build (F5), leave `E2E_SKIP_BUILD` unset. The debug profile uses a running Trunk server which the e2e tests don't start.

The tests take ~30–60 seconds once the app is built; the app window will open and close automatically.

---

### Building the report

`docs/report/build.ps1` needs version 11 of mermaid-cli, because version 12 removed the `-w` option the script uses:

```powershell
npm install -g --prefix "$env:APPDATA\npm" @mermaid-js/mermaid-cli@11
```

---

### Tailwind CSS v4

Tailwind v4 has no `tailwind.config.js`. The brand token palette (iron, stone,
steel, rune, bone) is declared in `input.css` inside an `@theme` block. Source:
`docs/arx-runa-brand.css`. The Trunk pre-build hook (`Trunk.toml`) compiles
`input.css` → `output.css` on every build.

### cargo bench — performance benchmarks

Benchmarks live in `src-tauri/benches/crypto_benchmarks.rs` and are driven by [Criterion.rs](https://bheisler.github.io/criterion.rs/book/).

```bash
cargo bench -p arx-runa-tauri --bench crypto_benchmarks
```

It has two parts:

| Benchmark | What it measures |
|---|---|
| `argon2id_derive_master_key` | Vault-unlock latency at production parameters (`m=65536 KiB, t=3, p=4`) |
| `chunk_crypto` | Chunk encrypt/decrypt throughput at 512 KiB and 4 MiB |

Criterion writes HTML reports. Open `target/criterion/report/index.html` to browse them. To compare two runs (e.g. before/after a change), install `critcmp`:

```bash
cargo install critcmp
cargo bench -p arx-runa-tauri --bench crypto_benchmarks -- --save-baseline before
# make your change
cargo bench -p arx-runa-tauri --bench crypto_benchmarks -- --save-baseline after
critcmp before after
```

The measured results are in Bilag D of the bachelor report.

---

### cargo fuzz — coverage-guided fuzzing

Fuzz targets live in `src-tauri/fuzz/fuzz_targets/`. They exercise the three parsing entry points that process untrusted cloud data.

| Target | What it fuzzes |
|---|---|
| `fuzz_vault_header` | JSON deserialization + structural validation of `VaultHeader` |
| `fuzz_manifest_backup` | Wire-format parsing of manifest backup blob (`[nonce\|ct\|tag]`) |
| `fuzz_parse_chunk_size` | String-to-u64 validation of `chunk_size_bytes` |

**Prerequisites:** cargo-fuzz uses libFuzzer, which is only available on **Linux and macOS**. On Windows, use WSL. CI doesn't run the fuzz targets.

```bash
# Install cargo-fuzz (requires nightly — one-time)
cargo install cargo-fuzz

# Run a target until interrupted (fuzzes indefinitely)
cd src-tauri
cargo +nightly fuzz run fuzz_vault_header

# Smoke test: run for 60 seconds then exit
cargo +nightly fuzz run fuzz_vault_header -- -max_total_time=60

# List all targets
cargo +nightly fuzz list
```

Inputs it finds are saved in `src-tauri/fuzz/corpus/<target>/` and crashes in `src-tauri/fuzz/artifacts/<target>/`. Both are git-ignored, so turn a crash into a normal test before you delete it.

The `fuzzing` Cargo feature exposes `pub(crate)` functions to the external fuzz crate. It must never be enabled in production builds.

---

### cargo geiger — unsafe block audit

`cargo geiger` maps every `unsafe` block in the compiled dependency tree, distinguishing between used and unused unsafe code per crate.

```bash
# Install (one-time)
cargo install cargo-geiger

# Run against the backend crate
cd src-tauri
cargo geiger
```

Expected output for Arx Runa:

- `arx-runa-tauri` is marked `!` (unsafe used). The unsafe code calls the operating system (locking keys in RAM, file permissions, finding USB drives), calls SQLCipher, or wipes typed passwords. Every `unsafe` block carries a `// SAFETY:` comment.
- **No unsafe** in `crypto/`, `auth/kdf.rs` or `sharing/`, except in tests.

Run `cargo geiger` after adding any dependency to verify no new unsafe surfaces have been introduced without review.

---

## Debugging

On Windows, install the VS Code C/C++ extension (`ms-vscode.cpptools`). Use a disposable vault and test files. The debugger can show sensitive values. The launch profile uses your normal app folder unless you add an `ARX_RUNA_DATA_DIR` entry to its `environment` array, for example `{ "name": "ARX_RUNA_DATA_DIR", "value": "${workspaceFolder}/target/debug-data" }`. Choose a separate storage folder for the test vault too.

1. In `src-tauri/src/ui/file_commands.rs`, set a breakpoint with **F9** on `validate_vault_path(vault_path)?;` inside `upload_file`. If Rust breakpoints are unavailable, enable **Debug: Allow Breakpoints Everywhere** in VS Code settings.
2. In **Run and Debug**, select **[Debug] Backend core (Windows)** and press **F5**. The task starts Trunk on port 1420, builds `target/debug/arx-runa.exe` and launches it under `cppvsdbg`. If the window is blank, check the `ui:dev` terminal for a failed build or a busy port.
3. Open the test vault and drop a file called `Invoice (1).pdf`. When the debugger pauses, press **F11** to step into `validate_vault_path`. Look for `path` in **Variables**. Use **Watch** to follow it across steps. Select the `upload_file` frame in **Call Stack** to see the caller's variables.
4. Return to the validation frame. Press **F10** to step over each check until you reach `vault_path_regex()`. Watch how the parentheses cause the check to fail. **Shift+F11** steps out, **F5** continues and **Shift+F5** stops debugging.

The [stepping keys](https://code.visualstudio.com/docs/debugtest/debugging) are the same as in Visual Studio with C#. Rust can show extra frames or take you into runtime code at `.await`. To see what happens after an async call, put a breakpoint on the next executable line and press **F5**. Use a valid filename for that run so validation succeeds.

This profile steps through native Rust in `src-tauri/src/`. The frontend in `src/` runs as WebAssembly in the webview. None of the three profiles attaches a frontend debugger.

Other profiles in `.vscode/launch.json`:

- **`[Run] Tauri dev (no debugger)`** — full app via `cargo tauri dev`, no debugger attached.
- **`[Run] Frontend dev server (trunk)`** — frontend only (`trunk serve --port 1420`).

---

## Claude Code setup (optional)

`CLAUDE.md` and `.claude/` hold the project's rules, skills and permissions, and one hook: when Claude finishes and Rust files have changed, it runs `cargo fmt` and clippy.

You start these yourself:

- `/release` publishes a new version, from the checks to the installers. `/release check` only runs the checks.
- `/fix-issue <number>` fixes an issue from [Known Issues](../known-issues.md), and lets you choose the design before it builds anything. Without a number, it takes the first step of the plan there, and can add others that belong with it. The changes are left uncommitted, so you can read them before you commit, push and open the pull request yourself.
- `/design-review` compares the design of the whole app with the best one Claude can think of, and lets you choose. `/design-review <number>` does the same for one part in depth: the design reviews in [Known Issues](../known-issues.md) have the numbers. It changes nothing before you have chosen, and then puts the work in the plan.
- `/interactive-design` and `/interactive-research` work through a design or a topic together with you.

Claude can also use these on its own:

- `/run-app` opens the app with a test vault and takes screenshots.
- `/add-scenario-test` writes a test for a whole flow in the backend, with a mock or a real cloud.
- `/add-e2e-test` writes a test that uses the built app through its window.

### rust-analyzer (LSP)

Shows Claude type errors right after an edit, and finds real definitions and callers. The plugin is turned on in `.claude/settings.json`. Set it up once:

```bash
rustup component add rust-analyzer
claude plugin install rust-analyzer-lsp@claude-plugins-official --scope project
```

VS Code uses the same component through the `rust-lang.rust-analyzer` extension.

### context7 (MCP)

Gives Claude current library documentation (Tauri, Leptos, tokio and others):

```bash
claude mcp add --scope user --transport http context7 https://mcp.context7.com/mcp
```

---

## Building release installers locally

Use this when you need to test the packaged installer without going through GitHub Actions.

### Prerequisites

Ensure you have completed the [First-time setup](#first-time-setup-after-cloning) and have the rclone sidecar in place (see [Rclone sidecar binaries](#rclone-sidecar-binaries)).

### Build

`createUpdaterArtifacts` is enabled, so a full bundle build signs the updater manifest and
therefore needs the updater **private** key in the environment. Without it, `cargo tauri build`
fails with *"A public key has been found, but no private key"*.

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content -Raw src-tauri\arxruna-updater.key
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "<password, or '' if none>"
cargo tauri build
```

This compiles the Leptos frontend via Trunk, embeds the WASM bundle, and produces the installers
plus a `.sig` file for the updater. `latest.json` is only made by the release workflow.

Notes:
- This is the **updater** signature (proves an update came from us), **not** OS code signing.
  Installers are unsigned, so Windows SmartScreen / macOS Gatekeeper warnings appear on first install.
- Contributors who only need to test the installer (not the update flow) can generate a throwaway
  key with `cargo tauri signer generate -w throwaway.key` and point the env vars at it.
- Builds that skip bundling (`cargo tauri build --no-bundle`, used by the e2e suite) do not need the key.

**Output locations:**

| Format | Path |
|---|---|
| NSIS installer (`.exe`) | `target\release\bundle\nsis\` |
| MSI installer (`.msi`) | `target\release\bundle\msi\` |
| macOS disk image (`.dmg`) | `target/release/bundle/dmg/` |
| Linux AppImage | `target/release/bundle/appimage/` |
| Linux `.deb` | `target/release/bundle/deb/` |

---

## Releases & versioning

Releases are built and published by `.github/workflows/release.yml`, triggered by pushing a
`v*` tag. The workflow builds per-OS bundles, signs the updater manifest, and publishes the
artifacts to the public **`salgaard/arx-runa-releases`** repo.

### Version is single-sourced

The application version lives in **one place**: `[workspace.package].version` in the root
`Cargo.toml`. Both crates inherit it via `version.workspace = true`, and Tauri reads the resolved
`arx-runa-tauri` version — `tauri.conf.json` intentionally has **no** `version` field. The in-app
version and the auto-updater both come from this build version, **not** from the git tag (the tag
only triggers the workflow and names the release).

In Claude Code, `/release` does all of this and checks the result. By hand:

1. Bump the version in the root `Cargo.toml` (`[workspace.package]` → `version`), e.g. `0.1.0` → `0.1.1`, and run `cargo update --workspace`. In `CHANGELOG.md`, change "Unreleased" to the version and the date, and add a new, empty "Unreleased" above it.
2. Merge it to `master` with a pull request, and wait until the CI run on `master` has passed on all three systems.
3. Tag the merge commit with the **matching** version and push the tag:
   ```bash
   git tag v0.1.1
   git push origin v0.1.1
   ```

Rules:
- Tag and workspace version must match (`vX.Y.Z` ↔ `version = "X.Y.Z"`).
- The version must strictly increase (semver) or the updater won't offer the update — a tag bump
  alone, with the version unchanged, ships a "release" that no installed app recognizes as newer.
- Never move or reuse a tag that has been pushed, because someone may already have that version. If a release
  fails because of the code, fix it and release the next patch version.

### Auto-updater

On startup the app checks for an update and offers to install it via a native dialog
(`spawn_update_check` in `src-tauri/src/lib.rs`). The check is best-effort — any failure is logged
at `warn!` and never blocks launch.

**One-time setup (already done).** Don't make a new key: installed apps only accept updates signed
with the current one.

1. Generate the updater keypair (free — this is an *update* signature, not OS code signing):
   ```
   cargo tauri signer generate -w src-tauri/arxruna-updater.key
   ```
2. Paste the printed public key into `tauri.conf.json` → `plugins.updater.pubkey`.
3. Add GitHub Actions secrets (Settings → Secrets → Actions):
   - `TAURI_SIGNING_PRIVATE_KEY` — full contents of `arxruna-updater.key`
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` — the key password (empty string if none)
4. Back up the private key (e.g. password manager). **Losing it means existing installs can never
   be updated again.** `*.key` is gitignored — never commit it.

**How updates reach users:** the release workflow makes `latest.json` and the `.sig` files. The updater endpoint is
`…/arx-runa-releases/releases/latest/download/latest.json`. Because `tauri-action` writes
`latest.json` with URLs pointing at the *build* repo, `release.yml` rewrites them to the public
releases repo before uploading (the `sed` line in "Download and rewrite latest.json").
After the first release, verify the URLs resolve to public, downloadable assets:
```bash
curl -sL https://github.com/salgaard/arx-runa-releases/releases/latest/download/latest.json
```

### Installer behaviour (NSIS)

- `installMode: currentUser` — installs under `%LOCALAPPDATA%`, no admin/UAC prompt.
- No OS code signing → SmartScreen ("Windows protected your PC") on first install and during the
  updater's installer run. Document the *More info → Run anyway* click-through for end users.

### CI action pinning

All GitHub Actions across `.github/workflows/` and `.github/actions/` are pinned to commit SHAs (with a trailing
`# version` comment) so a mutable tag can't silently swap the code that runs with repo secrets —
the secret-bearing `release.yml` and the credential-bearing `mirror.yml` in particular.
`.github/dependabot.yml` opens weekly grouped PRs to bump these SHAs; review and merge to adopt a
new version deliberately. To pin a new action or re-pin by hand, resolve the SHA:
```bash
gh api repos/<owner>/<repo>/commits/<tag> --jq .sha
```
