// The Settings page must know how the open vault is unlocked: with a key file or not, and with a
// recovery phrase or not (known issue 6).

const assert = require("assert");
const fs = require("fs");
const os = require("os");
const path = require("path");
const { testDataDirectory } = require("../helpers/app");
const {
  KEY_FILE_VAULT_NAME,
  TEST_VAULT_PASSWORD,
  answerFileDialog,
  clearMessages,
  createAndUnlockVault,
  lockVault,
  unlockExistingVault,
} = require("../helpers/vault");

const DELETE_WARNING = "Leaving this blank will permanently delete your recovery slot.";

describe("Settings of a vault with a key file", function () {
  this.timeout(360000);

  let folder;
  let keyFile;

  before(async function () {
    if (testDataDirectory) fs.mkdirSync(testDataDirectory, { recursive: true });
    folder = fs.mkdtempSync(path.join(testDataDirectory ?? os.tmpdir(), "arx-runa-key-file-"));
    keyFile = path.join(folder, "arx-runa.key");
    await createAndUnlockVault(browser, { name: KEY_FILE_VAULT_NAME, keyFileFolder: folder });
  });

  after(function () {
    fs.rmSync(folder, { recursive: true, force: true });
  });

  /** Opens another page first, so that Settings is always opened again. */
  async function openSettings() {
    await clearMessages(browser);
    for (const address of ["/", "/settings"]) {
      const link = await browser.$(`header a[href="${address}"]`);
      await link.waitForClickable({ timeout: 10000 });
      await link.click();
    }
    await (await browser.$('[data-testid="change-password"]')).waitForExist({ timeout: 10000 });
  }

  /** Clicks a button in one of the forms. */
  async function click(form, text) {
    const button = await browser.$(`[data-testid="${form}"]`).$(`button=${text}`);
    await button.waitForExist({ timeout: 5000 });
    await button.click();
  }

  /** Types into the password fields of a form, from the top. */
  async function typePasswords(form, passwords) {
    const fields = await browser.$$(`[data-testid="${form}"] input[type="password"]`);
    for (const [index, password] of passwords.entries()) {
      await fields[index].setValue(password);
    }
  }

  async function expectKeyFileForms() {
    for (const [form, button] of [
      ["set-up-recovery", "Browse"],
      ["change-password", "Choose Key File"],
      ["rotate-key-file", "Rotate Key File"],
    ]) {
      const found = await browser.$(`[data-testid="${form}"]`).$(`button=${button}`);
      await found.waitForExist({ timeout: 5000, timeoutMsg: `${form} has no "${button}"` });
    }
  }

  /** Waits until both forms that change keys say what happens to the recovery phrase, or neither does. */
  async function expectDeleteWarnings(expected) {
    const count = async () => (await browser.$$(`p=${DELETE_WARNING}`)).length;
    await browser
      .waitUntil(async () => (await count()) === expected, { timeout: 60000 })
      .catch(async () => assert.fail(`expected ${expected} warnings, got ${await count()}`));
  }

  async function setUpRecovery() {
    await answerFileDialog(browser, keyFile);
    await click("set-up-recovery", "Browse");
    await typePasswords("set-up-recovery", [TEST_VAULT_PASSWORD]);
    await click("set-up-recovery", "Set Up Recovery");
    const written = await browser.$("#phrase-ack");
    await written.waitForDisplayed({ timeout: 60000 });
    await written.click();
    await (await browser.$("button=Done")).click();
  }

  /** Changes the password to the same one, without the recovery phrase. */
  async function changePassword() {
    await answerFileDialog(browser, keyFile);
    await click("change-password", "Choose Key File");
    await typePasswords("change-password", [TEST_VAULT_PASSWORD, TEST_VAULT_PASSWORD, TEST_VAULT_PASSWORD]);
    await click("change-password", "Change Password");
  }

  /**
   * Handles this command with `handler`, which can call `original()`, until the window is loaded again.
   * `handler` runs in the window. It is sent as text, because the window may not make code from text itself.
   */
  async function replaceCommand(command, handler) {
    await browser.execute(`
      const { core } = window.__TAURI__;
      const handler = ${handler};
      const invoke = (called, args) => {
        const original = () => core.invoke(called, args);
        return called === "${command}" ? handler(original) : original();
      };
      window.__TAURI__ = { ...window.__TAURI__, core: { ...core, invoke } };
    `);
  }

  it("asks for the key file after the vault was created", async function () {
    await openSettings();
    await expectKeyFileForms();
  });

  it("asks for the key file after the vault was unlocked", async function () {
    await lockVault(browser);
    await unlockExistingVault(browser, { name: KEY_FILE_VAULT_NAME, keyFile });
    await openSettings();
    await expectKeyFileForms();
  });

  it("says that the key file is missing before it sets up a recovery phrase", async function () {
    await typePasswords("set-up-recovery", [TEST_VAULT_PASSWORD]);
    await click("set-up-recovery", "Set Up Recovery");
    const form = await browser.$('[data-testid="set-up-recovery"]');
    await browser
      .waitUntil(async () => (await form.getText()).includes("Please select the key file"), { timeout: 10000 })
      .catch(async () => assert.fail(`got: ${await form.getText()}`));
  });

  it("warns that a new recovery phrase would be deleted", async function () {
    await openSettings();
    await expectDeleteWarnings(0);
    await setUpRecovery();
    await expectDeleteWarnings(2);
  });

  it("stops warning when the recovery phrase was deleted", async function () {
    await changePassword();
    await (await browser.$('[data-testid="key-change-message"]')).waitForExist({ timeout: 60000 });
    await expectDeleteWarnings(0);
    const message = await browser.$('[data-testid="key-change-message"]');
    assert.ok(await message.isExisting(), "the page must still say that the password was changed");
  });

  it("forgets the old key file after a rotation", async function () {
    const newFolder = path.join(folder, "new");
    fs.mkdirSync(newFolder);
    await answerFileDialog(browser, keyFile);
    await click("set-up-recovery", "Browse");
    await click("rotate-key-file", "Choose Key File");
    await answerFileDialog(browser, newFolder);
    await click("rotate-key-file", "Choose Directory");
    await typePasswords("rotate-key-file", [TEST_VAULT_PASSWORD]);
    await click("rotate-key-file", "Rotate Key File");
    const message = await browser.$('[data-testid="rotate-key-file"] [data-testid="key-change-message"]');
    await message.waitForExist({ timeout: 60000 });
    const oldKeyFile = keyFile;
    keyFile = path.join(newFolder, "arx-runa.key");

    const page = await (await browser.$("main")).getText();
    assert.ok(!page.includes(oldKeyFile), `the old key file is still selected: ${page}`);
  });

  it("follows a change that ends after the user has left the page and come back", async function () {
    await setUpRecovery();
    await expectDeleteWarnings(2);
    await replaceCommand("change_password", async (original) => {
      await new Promise((resolve) => { window.testStartChange = resolve; });
      return original();
    });
    await changePassword();
    await browser.waitUntil(() => browser.execute(() => Boolean(window.testStartChange)), { timeout: 10000 });
    await openSettings();
    await expectDeleteWarnings(2);

    await browser.execute(() => window.testStartChange());

    await expectDeleteWarnings(0);
  });

  it("shows no forms for the keys when it doesn't know what opens the vault", async function () {
    await replaceCommand("get_unlock_methods", async () => {
      throw { kind: "vaultLocked", message: "Vault is locked" };
    });
    await (await browser.$('header a[href="/"]')).click();
    await (await browser.$('header a[href="/settings"]')).click();

    await (await browser.$("div*=Vault is locked")).waitForExist({ timeout: 10000 });
    for (const form of ["set-up-recovery", "change-password", "rotate-key-file"]) {
      assert.ok(!(await (await browser.$(`[data-testid="${form}"]`)).isExisting()), `${form} is shown`);
    }
  });
});
