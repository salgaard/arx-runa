---
description: Build Arx Runa, open it with a test vault and take screenshots. Use it to see a change in the window, to check that a page looks right, or when asked to run or show the app.
argument-hint: "[what to look at]"
---

# Run the app

`src-tauri/tests/e2e/run-app.js` builds the app, creates a test vault, takes screenshots and removes the vault again. It takes about a minute, or more if the backend has to be rebuilt. Windows and Linux only, like the e2e tests; the setup is in `docs/guides/development.md`.

One picture of every page:

```bash
node src-tauri/tests/e2e/run-app.js <scratchpad>/screenshots
```

Anything else needs a steps file in the scratchpad. The vault is open when it starts:

```js
module.exports = async ({ browser, screenshot, openPage }) => {
  await openPage("/settings"); // "/", "/destinations", "/contacts", "/shares", "/settings"
  await (await browser.$("button=Set Up Recovery")).click();
  await screenshot("recovery");
};
```

```bash
node src-tauri/tests/e2e/run-app.js <scratchpad>/screenshots <scratchpad>/steps.js
```

- `browser` is WebdriverIO: `browser.$('[data-testid="..."]')`, `.click()`, `.setValue()`, `.getText()`.
- `button=Upload File` finds a button by its text. For a file in the list, use `//*[text()="one.txt"]`: `*=one.txt` doesn't find it.
- If a step fails, the output ends with the error, `failed.png` shows the window at that moment, and the exit code is 1. Don't shorten the output with `| tail` or `| grep`: the exit code is then 0, also when a step failed. Write it to a file in the scratchpad and read that.
- Messages in the corner can cover buttons. `clearMessages(browser)` from `helpers/vault` closes them.
- `E2E_SKIP_BUILD=1` reuses the last build. Only use it when nothing has changed since the last run of this program or the e2e tests: a plain `cargo build` gives an empty window.
- File dialogs belong to the operating system and can't be clicked from here. Call `await answerFileDialog("C:\\folder\\arx-runa.key")` before the click that opens one: every dialog then returns that path, or acts as cancelled with `null`. Call it again after `browser.refresh()`. If a change touches the dialog itself, ask the user to try it.

## Files, syncing and the log

The test vault has no storage folder (known issue 39), so every sync fails with "Manifest backup error". Add a folder and make it the primary first, before you upload anything. Run this from the root of the repo:

```js
const fs = require("node:fs");
const path = require("node:path");
const helpers = path.resolve("src-tauri/tests/e2e/helpers");
const { testDataDirectory } = require(path.join(helpers, "app"));
const { clearMessages } = require(path.join(helpers, "vault"));

module.exports = async ({ browser, screenshot, openPage, answerFileDialog }) => {
  const click = async (selector) => (await browser.$(selector)).click();
  const waitFor = async (selector, options) => (await browser.$(selector)).waitForExist({ timeout: 10000, ...options });

  // Add a destination and make it the primary.
  await openPage("/destinations");
  await (await browser.$('input[placeholder="My backup"]')).setValue("Main storage");
  await (await browser.$('input[placeholder="Default app data directory"]')).setValue(path.join(testDataDirectory, "main"));
  await click("button=Add Destination");
  await waitFor("button=Set as Primary");
  await clearMessages(browser);
  await click("button=Set as Primary");
  await waitFor('//*[contains(text(),"Primary destination updated.")]');

  // Upload a file.
  const file = path.join(testDataDirectory, "one.txt");
  fs.writeFileSync(file, "content");
  await openPage("/");
  await answerFileDialog(file);
  await clearMessages(browser);
  await click("button=Upload File");
  await waitFor('//*[text()="one.txt"]');
  await waitFor('[data-testid="progress-modal"]', { reverse: true });

  // Sync. The button is off while the sync runs.
  await click('[data-testid="sync-button"]');
  await browser.pause(500);
  await (await browser.$('[data-testid="sync-button"]')).waitForEnabled({ timeout: 40000 });
  await screenshot("synced");

  // Print the app's log. It is deleted with the test vault, so do it here.
  const logs = path.join(testDataDirectory, "logs");
  for (const name of fs.readdirSync(logs)) {
    console.log(fs.readFileSync(path.join(logs, name), "utf8").slice(-3000));
  }
};
```

To see the log of a step that fails, put the steps in `try` and print the log in `finally`. `RUST_LOG=debug` in front of the command gives more details.

## Look at the result

Read the pictures and look for what the change should have done, and for anything that is cut off, overlapping or unreadable.
