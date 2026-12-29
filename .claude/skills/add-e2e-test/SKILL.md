---
description: Write or change an e2e test in src-tauri/tests/e2e/specs, which uses the built app through its window. Use it when only the window can show the problem, such as a button, a message or a page. For backend logic, use add-scenario-test.
argument-hint: "<what the user does and sees>"
---

# E2e test

Test: $ARGUMENTS

1. **Check that it needs the window.** These tests are slow. If a scenario test can show the problem, write that instead.
2. **Choose the file.** Add it to the spec in `src-tauri/tests/e2e/specs` with the same subject, or make a new `<subject>.spec.js`.
3. **Read `helpers/vault.js`** before writing. It creates, opens and locks the test vault, chooses a storage folder, closes messages and answers file dialogs.
4. **Run only that spec**, from the root of the repo:

   ```bash
   npm --prefix src-tauri/tests/e2e test -- --spec specs/<subject>.spec.js
   ```

   It builds the app first. `E2E_SKIP_BUILD=1` in front of it reuses the last build: only use it if nothing but the e2e tests has changed since the last e2e test or `run-app`, and never after `cargo test` or `cargo build`: they replace the app with one that has an empty window. Don't run it at the same time as another e2e test or `run-app`: they delete each other's vaults.

   If the bug isn't fixed yet, the test must fail, and for the right reason.

## What goes wrong easily

- Every spec file starts the app again, but the vaults of earlier specs are still in the list. Never expect an empty list, or exactly one vault.
- Messages in the corner cover buttons. Call `clearMessages(browser)` before a click there.
- Wait for what the user would see, with `waitForExist` or `waitUntil`, not for a fixed time. The CI is much slower than your computer.
- Find elements by `data-testid`. If there is none, add it to the component in `src`.
- File dialogs belong to the operating system. Call `answerFileDialog(browser, path)` before the click that opens one, and again after `browser.refresh()`.
- Signing in to a cloud needs an account. `storage_choice.spec.js` shows how to replace the answers of the backend.
- The CI tests a release build, which uses the app's real folder. `testDataDirectory` is then `null`, so save test files in a new folder in `os.tmpdir()` and remove it at the end. Only vaults with a name from `cleanupTestVaults` are removed, so use one of those names or add yours there.
