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
- If a step fails, `failed.png` shows the window at that moment.
- `E2E_SKIP_BUILD=1` reuses the last build. Only use it when nothing has changed since the last run of this program or the e2e tests: a plain `cargo build` gives an empty window.
- File dialogs belong to the operating system and can't be clicked from here. Call `await answerFileDialog("C:\\folder\\arx-runa.key")` before the click that opens one: every dialog then returns that path, or acts as cancelled with `null`. Call it again after `browser.refresh()`. If a change touches the dialog itself, ask the user to try it.

Read the pictures and look for what the change should have done, and for anything that is cut off, overlapping or unreadable.
