// What everybody does with files: add, open, save and delete them (known issue 127). The window with the
// progress must always close, because it covers everything else (known issue 68).

const assert = require("assert");
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");
const {
  FILES_VAULT_NAME,
  answerFileDialog,
  clearMessages,
  createAndUnlockVault,
  createTestFolder,
  lockVault,
  unlockExistingVault,
} = require("../helpers/vault");

const TEXT_FILE = "note.txt";
const LARGE_FILE = "large.bin";
const EMPTY_FILE = "empty.txt";
const FILES = {
  [TEXT_FILE]: Buffer.from("Blåbær, naïve, 東京 🔑\nsecond line"),
  // Three chunks of 4 MiB.
  [LARGE_FILE]: crypto.randomBytes(9 * 1024 * 1024 + 123),
  [EMPTY_FILE]: Buffer.alloc(0),
};

describe("Files in a vault", function () {
  this.timeout(360000);

  let folder;

  before(async function () {
    folder = createTestFolder();
    for (const [name, contents] of Object.entries(FILES)) {
      fs.writeFileSync(path.join(folder, name), contents);
    }
    await createAndUnlockVault(browser, { name: FILES_VAULT_NAME });
  });

  /** Opens the top folder of the vault, without the messages of the test before. */
  async function openVaultPage() {
    await clearMessages(browser);
    for (const address of ["/settings", "/"]) {
      const link = await browser.$(`header a[href="${address}"]`);
      await link.waitForClickable({ timeout: 10000 });
      await link.click();
    }
    await (await browser.$('[data-testid="file-list"]')).waitForExist({ timeout: 10000 });
  }

  beforeEach(openVaultPage);

  const rowSelector = (name) => `//*[@data-testid="file-row"][span[normalize-space()="${name}"]]`;

  /** Returns the line of a file or folder in the list, as soon as it is there. */
  async function findRow(name) {
    const row = await browser.$(rowSelector(name));
    await row.waitForExist({ timeout: 60000, timeoutMsg: `${name} isn't in the list` });
    return row;
  }

  async function expectNoProgressWindow() {
    const progress = await browser.$('[data-testid="progress-modal"]');
    await progress.waitForExist({
      reverse: true,
      timeout: 10000,
      timeoutMsg: "the window with the progress is still open",
    });
  }

  async function startAdding(source) {
    await answerFileDialog(browser, source);
    await (await browser.$("button=Upload File")).click();
  }

  async function startSaving(name, target) {
    await answerFileDialog(browser, target);
    await (await findRow(name)).$('button[title="Download"]').click();
    await (await browser.$("button=Export Anyway")).click();
  }

  /** Saves the file from the vault, and compares it with the one that was added. */
  async function expectSavedUnchanged(name) {
    const target = path.join(folder, `saved-${Date.now()}-${name}`);
    await startSaving(name, target);
    await browser.waitUntil(() => fs.existsSync(target) && fs.readFileSync(target).equals(FILES[name]), {
      timeout: 60000,
      timeoutMsg: `${name} wasn't saved, or isn't the same as before`,
    });
    await expectNoProgressWindow();
  }

  /** Opens the file in the viewer, and compares the text with the one that was added. */
  async function expectShownText(name) {
    await (await findRow(name)).$(`span*=${name}`).click();
    const text = await browser.$('[data-testid="file-viewer"] pre');
    await text.waitForExist({ timeout: 10000 });
    assert.strictEqual(await text.getProperty("textContent"), FILES[name].toString());
    await expectNoProgressWindow();
    await browser.$('[data-testid="file-viewer"]').$("button=✕").click();
    await text.waitForExist({ reverse: true, timeout: 5000 });
  }

  /**
   * Drops files on the window, once for each list of paths, without a pause in between.
   *
   * A real drop needs the mouse, so the page gets the events from here.
   */
  async function drop(...drops) {
    await browser.execute(() => {
      const getCurrentWebviewWindow = () => ({
        onDragDropEvent: async (handler) => {
          window.testDrop = handler;
          return () => {};
        },
      });
      const { webviewWindow } = window.__TAURI__;
      window.__TAURI__ = { ...window.__TAURI__, webviewWindow: { ...webviewWindow, getCurrentWebviewWindow } };
    });
    await openVaultPage();
    await browser.execute((allPaths) => {
      for (const paths of allPaths) window.testDrop({ payload: { type: "drop", paths } });
    }, drops);
  }

  for (const name of Object.keys(FILES)) {
    it(`adds ${name}, and saves it unchanged`, async function () {
      await startAdding(path.join(folder, name));
      await findRow(name);
      await expectNoProgressWindow();
      await expectSavedUnchanged(name);
    });
  }

  it("shows text, also with letters that aren't English", async function () {
    await expectShownText(TEXT_FILE);
  });

  it("shows an empty file", async function () {
    await expectShownText(EMPTY_FILE);
  });

  it("still has the files after a lock", async function () {
    await lockVault(browser);
    await unlockExistingVault(browser, { name: FILES_VAULT_NAME });
    await clearMessages(browser);
    await expectShownText(TEXT_FILE);
    await expectSavedUnchanged(LARGE_FILE);
  });

  it("says that a file couldn't be added", async function () {
    await startAdding(path.join(folder, "missing.txt"));
    await (await browser.$("p=File system error")).waitForExist({ timeout: 10000 });
    await expectNoProgressWindow();
  });

  it("says that a file couldn't be saved", async function () {
    await startSaving(TEXT_FILE, path.join(folder, "missing-folder", TEXT_FILE));
    await (await browser.$("p=File system error")).waitForExist({ timeout: 10000 });
    await expectNoProgressWindow();
  });

  it("adds a dropped folder once, also if the drop is reported twice", async function () {
    const dropped = path.join(folder, "dropped");
    fs.mkdirSync(path.join(dropped, "inner"), { recursive: true });
    for (const name of [TEXT_FILE, EMPTY_FILE]) {
      fs.copyFileSync(path.join(folder, name), path.join(dropped, name));
    }

    await drop([dropped], [dropped]);

    const row = await findRow("dropped");
    await expectNoProgressWindow();
    // Long enough for a second one to appear.
    await browser.pause(1000);
    assert.strictEqual((await browser.$$(rowSelector("dropped"))).length, 1);
    await row.$("span*=dropped").click();
    for (const name of [TEXT_FILE, EMPTY_FILE, "inner"]) {
      await findRow(name);
      assert.strictEqual((await browser.$$(rowSelector(name))).length, 1, `${name} is there more than once`);
    }
    await expectShownText(TEXT_FILE);
  });

  it("says that dropped files weren't added while others still are", async function () {
    const [first, second] = ["first.txt", "second.txt"].map((name) => path.join(folder, name));
    for (const file of [first, second]) fs.writeFileSync(file, "dropped");

    await drop([first], [second]);

    await findRow("first.txt");
    await (await browser.$("span*=weren't added")).waitForExist({ timeout: 5000 });
    assert.ok(!(await browser.$(rowSelector("second.txt")).isExisting()), "it is added after all");
  });

  it("deletes a file", async function () {
    await (await findRow(TEXT_FILE)).$('button[title="Delete"]').click();
    await (await browser.$("button=Delete")).click();
    await browser.$(rowSelector(TEXT_FILE)).waitForExist({ reverse: true, timeout: 10000 });
    await findRow(LARGE_FILE);
  });
});
