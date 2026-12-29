// Shared helpers for using the app through its window, for the e2e tests and run-app.js.
//
// The test vault only has a password, unless a test asks for a key file.

const fs = require("fs");
const os = require("os");
const path = require("path");
const { testDataDirectory } = require("./app");

const TEST_VAULT_PASSWORD = "e2e-test-password-arx-runa-2026";
const TEST_VAULT_NAME = "e2e-test-vault";
const LOADING_STATE_VAULT_NAME = "loading-state-test-vault";
const KEY_FILE_VAULT_NAME = "key-file-test-vault";
const FILES_VAULT_NAME = "files-test-vault";
const TEST_VAULT_NAMES = [TEST_VAULT_NAME, LOADING_STATE_VAULT_NAME, KEY_FILE_VAULT_NAME, FILES_VAULT_NAME];

// The storage folders of the test vaults, and the folders from `createTestFolder`.
const storageRoot = path.join(testDataDirectory ?? os.tmpdir(), "arx-runa-e2e-storage");

/**
 * Makes an empty folder for the files of a test, and returns it. It is removed after the run, together with
 * the test vaults.
 */
function createTestFolder() {
  fs.mkdirSync(storageRoot, { recursive: true });
  return fs.mkdtempSync(path.join(storageRoot, "files-"));
}

/**
 * Dismisses the demo-warning modal that opens on every app launch.
 *
 * It covers the window until it is dismissed. Every spec file launches the app again, so each one
 * meets it. Does nothing if it was already closed in this launch.
 */
async function dismissDemoWarning(browser) {
  const dismiss = await browser.$('[data-testid="demo-warning-dismiss"]');
  if (await dismiss.isExisting()) {
    await dismiss.click();
    await dismiss.waitForExist({ reverse: true, timeout: 5000 });
  }
}

/**
 * Returns whether the picker shows at least one vault card. Earlier suites leave
 * their own cards behind, and WebdriverIO 10 rejects `$` when it matches several.
 */
async function hasVaultCard(browser) {
  const cards = await browser.$$('[data-testid="vault-card"]');
  return cards.length > 0;
}

/**
 * Chooses a new folder as the storage, in a form that asks for one. Returns the folder.
 */
async function chooseStorageFolder(browser) {
  const folder = path.join(storageRoot, `storage-${Date.now()}`);
  await (await browser.$('[data-testid="storage-Folder"]')).click();
  const input = await browser.$('[data-testid="storage-folder"]');
  await input.waitForExist({ timeout: 5000 });
  await input.setValue(folder);
  return folder;
}

/**
 * Creates a new vault via the UI and leaves the session unlocked. Its storage is an empty folder.
 * With a `keyFileFolder`, the vault also needs the key file `arx-runa.key` that is saved there, and
 * file dialogs are answered. Expects the VaultPicker to be visible on entry.
 */
async function createAndUnlockVault(browser, { name = TEST_VAULT_NAME, keyFileFolder = null } = {}) {
  // Wait for the WebView to navigate away from about:blank to tauri://localhost.
  // tauri-driver connects immediately on process start, before WebView2 has
  // loaded the app page, so a fixed sleep is not reliable.
  await browser.waitUntil(
    async () => {
      const url = await browser.getUrl();
      return url && url !== "about:blank";
    },
    { timeout: 30000, timeoutMsg: "App URL never left about:blank" },
  );

  // Log diagnostics so failures are easy to diagnose.
  const url = await browser.getUrl();
  const title = await browser.getTitle();
  const readyState = await browser.execute(() => document.readyState);
  console.log("[e2e] url:", url, "| title:", title, "| readyState:", readyState);

  // Wait for the DOM to be fully loaded and Leptos/WASM to render.
  await browser.waitUntil(
    async () => {
      const rs = await browser.execute(() => document.readyState);
      return rs === "complete";
    },
    { timeout: 30000, timeoutMsg: "document never reached readyState=complete" },
  );

  // Wait for Leptos/WASM to mount at least one child into <body>.
  await browser.waitUntil(
    async () => {
      const count = await browser.execute(
        () => document.body.childElementCount,
      );
      return count > 0;
    },
    { timeout: 30000, timeoutMsg: "Leptos WASM never mounted into <body>" },
  );

  const bodyHtml = await browser.execute(() => document.body.innerHTML);
  console.log("[e2e] body snapshot (first 2000 chars):", bodyHtml.slice(0, 2000));

  const createBtn = await browser.$('[data-testid="create-vault-button"]');
  await createBtn.waitForExist({ timeout: 15000 });

  // The demo-warning modal overlays the picker on first launch; dismiss it
  // before the click so it isn't intercepted.
  await dismissDemoWarning(browser);

  await createBtn.click();

  // Fill vault name.
  const nameInput = await browser.$('[data-testid="vault-name-input"]');
  await nameInput.waitForExist({ timeout: 5000 });
  await nameInput.setValue(name);

  // Fill password.
  const passwordInput = await browser.$('[data-testid="create-password-input"]');
  await passwordInput.setValue(TEST_VAULT_PASSWORD);

  const tierSelect = await browser.$('[data-testid="tier-select"]');
  await tierSelect.selectByAttribute("value", keyFileFolder ? "2" : "1");
  if (keyFileFolder) {
    await answerFileDialog(browser, keyFileFolder);
    await (await browser.$("button=Browse")).click();
    await (await browser.$(`span=${keyFileFolder}`)).waitForExist({ timeout: 5000 });
  }

  await chooseStorageFolder(browser);

  // Submit.
  const submitBtn = await browser.$('[data-testid="create-vault-submit"]');
  await submitBtn.click();

  if (keyFileFolder) {
    const understood = await browser.$("button=I understand");
    await understood.waitForExist({ timeout: 15000 });
    await understood.click();
  }

  // After creation a "Set up recovery phrase?" modal appears for all tiers.
  // Dismiss it with "Remind Me Later" so the session can complete unlocking.
  const remindLater = await browser.$('[data-testid="recovery-remind-later"]');
  await remindLater.waitForExist({ timeout: 15000 });
  await remindLater.click();

  // Wait for the lock button to appear, confirming the vault is unlocked.
  await browser.waitUntil(
    async () => {
      const lockBtn = await browser.$('[data-testid="lock-button"]');
      return lockBtn.isExisting();
    },
    { timeout: 20000, timeoutMsg: "Vault did not unlock within 20s after creation" },
  );
}

/**
 * Waits until no messages are left in the top right corner, and closes the ones that stay.
 *
 * Every unlock shows one for a few seconds. They stack up and cover the vault cards and the
 * sync button, and a covered element can't be clicked.
 */
async function clearMessages(browser) {
  await browser.waitUntil(
    () =>
      browser.execute(() => {
        const messages = document.querySelectorAll(".toast-item");
        messages.forEach((message) =>
          message.querySelector('[data-testid="toast-dismiss"]')?.click(),
        );
        return messages.length === 0;
      }),
    { timeout: 15000, timeoutMsg: "Messages still cover the window after 15s" },
  );
}

/**
 * Lets every file dialog return `chosenPath` from now on, or act as cancelled with `null`.
 *
 * The dialogs belong to the operating system and can't be clicked from here, so they are replaced in
 * the window. `browser.refresh()` brings the real ones back.
 */
async function answerFileDialog(browser, chosenPath) {
  await browser.execute((answer) => {
    const choose = async () => answer;
    window.__TAURI_PLUGIN_DIALOG__ = { ...window.__TAURI_PLUGIN_DIALOG__, open: choose, save: choose };
  }, chosenPath);
}

/**
 * Clicks the card of the vault with this name in the picker, which opens the password form.
 */
async function openTestVault(browser, name = TEST_VAULT_NAME) {
  // The picker may show several vault cards, from previous suites or the
  // developer's own vaults. Select by known test vault name so we don't submit
  // a password to the wrong vault.
  await browser.waitUntil(
    () => hasVaultCard(browser),
    { timeout: 20000, timeoutMsg: "No vault cards found in picker" },
  );
  const vaultCards = await browser.$$('[data-testid="vault-card"]');
  let targetCard = null;
  for (const card of vaultCards) {
    const text = await card.getText();
    if (text.includes(name)) {
      targetCard = card;
      break;
    }
  }
  if (!targetCard) {
    throw new Error(`Test vault card not found: ${name}`);
  }
  await clearMessages(browser);
  await targetCard.click();
}

/**
 * Unlocks the vault with this name, with its key file if it needs one. Expects the vault picker to be
 * visible on entry.
 */
async function unlockExistingVault(browser, { name = TEST_VAULT_NAME, keyFile = null } = {}) {
  await openTestVault(browser, name);

  const passwordInput = await browser.$('[data-testid="password-input"]');
  await passwordInput.waitForExist({ timeout: 10000 });
  await passwordInput.setValue(TEST_VAULT_PASSWORD);
  if (keyFile) {
    await answerFileDialog(browser, keyFile);
    await (await browser.$("button=Browse")).click();
    await (await browser.$(`span=${keyFile}`)).waitForExist({ timeout: 5000 });
  }

  const submitBtn = await browser.$('[data-testid="login-submit"]');
  await submitBtn.click();

  await browser.waitUntil(
    async () => {
      const lockBtn = await browser.$('[data-testid="lock-button"]');
      return lockBtn.isExisting();
    },
    { timeout: 180000, timeoutMsg: "Vault did not unlock within 180s" },
  );
}

/**
 * Locks the vault. Expects the lock button to be visible on entry.
 * Waits for the vault picker to reappear before returning.
 */
async function lockVault(browser) {
  const lockBtn = await browser.$('[data-testid="lock-button"]');
  await lockBtn.waitForExist({ timeout: 5000 });
  await lockBtn.click();

  await browser.waitUntil(
    async () => {
      const createBtn = await browser.$('[data-testid="create-vault-button"]');
      return (await hasVaultCard(browser)) || (await createBtn.isExisting());
    },
    { timeout: 20000, timeoutMsg: "Vault did not lock within 20s" },
  );
}

// Removes everything the e2e tests and run-app.js have created.
function cleanupTestVaults() {
  fs.rmSync(storageRoot, { recursive: true, force: true });
  if (testDataDirectory) {
    fs.rmSync(testDataDirectory, { recursive: true, force: true });
    return;
  }

  // A release build uses the app's real folder, so only remove the vaults with the tests' names.
  const platform = os.platform();
  let dataDir;
  if (platform === "win32") {
    dataDir = process.env.APPDATA;
  } else if (platform === "darwin") {
    dataDir = path.join(os.homedir(), "Library", "Application Support");
  } else {
    dataDir =
      process.env.XDG_DATA_HOME ||
      path.join(os.homedir(), ".local", "share");
  }

  if (!dataDir) {
    console.warn("[e2e cleanup] Cannot determine data dir; skipping vault cleanup");
    return;
  }

  const vaultRoot = path.join(dataDir, "arx-runa", "vaults");
  if (!fs.existsSync(vaultRoot)) return;

  let removed = 0;
  for (const entry of fs.readdirSync(vaultRoot, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const vaultDir = path.join(vaultRoot, entry.name);
    const headerPath = path.join(vaultDir, "vault-header.json");
    if (!fs.existsSync(headerPath)) continue;
    try {
      const header = JSON.parse(fs.readFileSync(headerPath, "utf8"));
      if (TEST_VAULT_NAMES.includes(header.name)) {
        fs.rmSync(vaultDir, { recursive: true, force: true });
        console.log(`[e2e cleanup] Removed test vault: ${vaultDir}`);
        removed++;
      }
    } catch (err) {
      console.warn(
        `[e2e cleanup] Could not process ${headerPath}: ${err.message}`,
      );
    }
  }
  if (removed === 0) {
    console.log("[e2e cleanup] No test vaults found to remove");
  }
}

module.exports = {
  cleanupTestVaults,
  TEST_VAULT_NAME,
  TEST_VAULT_PASSWORD,
  LOADING_STATE_VAULT_NAME,
  KEY_FILE_VAULT_NAME,
  FILES_VAULT_NAME,
  createTestFolder,
  chooseStorageFolder,
  createAndUnlockVault,
  unlockExistingVault,
  lockVault,
  dismissDemoWarning,
  hasVaultCard,
  openTestVault,
  clearMessages,
  answerFileDialog,
};
