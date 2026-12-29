---
description: Write or change a scenario test in src-tauri/src/tests, which runs a whole backend flow (auth, backup, sync, sharing or destinations) without the window, against a mock or a real cloud. Use it when a change or bug spans several backend modules, or depends on how a real cloud behaves.
argument-hint: "<scenario>"
---

# Scenario test

Scenario: $ARGUMENTS

1. **Choose the file.** Search for `^//!` in `src-tauri/src/tests`: every scenario file starts with what it covers. If none fits, make a new `scenarios_<subject>.rs` that starts the same way, and add it to `mod.rs`.
2. **Read what is already there**, instead of building it again:
   - the tests in the chosen file
   - `src-tauri/src/auth/ceremonies/test_support.rs`: test vaults, a second device, keys and passwords
   - `src-tauri/src/storage/cloud/mock.rs`: the mock cloud, and how to let it fail
3. **Test the backend function, not the command.** If the bug is in the command itself, `tauri::test::mock_app()` gives the `State` that it needs: see `test_pull_and_change_of_primary_wait_for_a_running_sync`. Such a test must lock the vault at the end, because Tauri never drops the state of a test app. Commands that start rclone or need the real window can't be tested this way.
4. **Run it:** `cargo test -p arx-runa-tauri <test_name>`. If the bug isn't fixed yet, the test must fail, and for the right reason. Otherwise find out why, and don't change what the test expects just to make it pass.

## On a real cloud

Only for what the mock can't show: how a provider or rclone behaves. These tests are in `scenarios_real_cloud.rs`, which has a transport for each provider.

- Mark it `#[ignore = "needs a login, see docs/guides/development.md"]`.
- Give it its own path in the cloud, so test runs don't meet.
- Remove its files from the cloud before the assertions, so nothing stays behind when one fails.
- Run it with `cargo test -p arx-runa-tauri <test_name> -- --ignored`. If a login is missing, say that the test hasn't run.
