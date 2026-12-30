// The form for a new vault must not continue without a complete storage (known issue 39).

const assert = require("assert");
const { chooseStorageFolder, clearMessages, dismissDemoWarning } = require("../helpers/vault");

const VAULT_NAME = "storage-choice-test-vault";

/** Opens the form for a new vault and fills in everything but the storage. */
async function openForm() {
  const createButton = await browser.$('[data-testid="create-vault-button"]');
  await createButton.waitForExist({ timeout: 30000 });
  await dismissDemoWarning(browser);
  await createButton.click();
  const name = await browser.$('[data-testid="vault-name-input"]');
  await name.waitForExist({ timeout: 5000 });
  await name.setValue(VAULT_NAME);
  await (await browser.$('[data-testid="create-password-input"]')).setValue("storage-choice-test-pw");
  await (await browser.$('[data-testid="tier-select"]')).selectByAttribute("value", "1");
}

describe("Storage of a new vault", function () {
  before(openForm);

  /** Clicks "Create Vault" and expects this message instead of a vault. */
  async function expectRefusal(text) {
    await clearMessages(browser);
    await (await browser.$('[data-testid="create-vault-submit"]')).click();
    // The message fades in, and its text is only there after that.
    let shown = "";
    await browser.waitUntil(
      async () => {
        const message = await browser.$(".toast-item");
        shown = (await message.isExisting()) ? await message.getText() : "";
        return shown.includes(text);
      },
      { timeout: 10000 },
    ).catch(() => assert.fail(`expected "${text}", got "${shown}"`));
  }

  it("is refused before a storage is chosen", async function () {
    await expectRefusal("Choose a storage");
  });

  it("is refused without a folder", async function () {
    await (await browser.$('[data-testid="storage-Folder"]')).click();
    await expectRefusal("Choose a folder for the storage");
  });

  it("doesn't use the folder after another kind of storage is chosen", async function () {
    await chooseStorageFolder(browser);
    await (await browser.$('[data-testid="storage-OneDrive"]')).click();
    await expectRefusal("Connect OneDrive first");
  });

  it("is refused by the backend if the folder isn't a full path", async function () {
    await (await browser.$('[data-testid="storage-Folder"]')).click();
    await (await browser.$('[data-testid="storage-folder"]')).setValue("backup");
    await expectRefusal("Type the full path of the folder");
  });

  it("leaves no vault behind", async function () {
    await browser.refresh();
    await (await browser.$('[data-testid="create-vault-button"]')).waitForExist({ timeout: 30000 });
    // The cards appear after the button. Earlier suites can have left some of their own.
    await browser.pause(1000);
    const page = await (await browser.$("body")).getText();
    assert.ok(!page.includes(VAULT_NAME), "a refused vault is in the list");
  });
});

// A real sign-in needs an account, so the answers of the backend are replaced in the window.
describe("Signing in to a storage", function () {
  beforeEach(async function () {
    await browser.refresh();
    await openForm();
    await browser.execute(() => {
      const { core } = window.__TAURI__;
      window.testCalls = [];
      window.testPollAnswer = async () => ({ status: "pending" });
      const answers = {
        begin_onedrive_setup: async () => ({ setupId: "test-setup", authUrl: "https://example.com" }),
        poll_oauth_setup: () => window.testPollAnswer(),
        cancel_oauth_setup: async () => null,
        create_vault: async () => {
          throw { kind: "alreadyExists", message: "There is already a vault in this folder." };
        },
      };
      // Tauri sends a Map as an object too.
      const asSent = (key, value) => (value instanceof Map ? Object.fromEntries(value) : value);
      const invoke = (command, args) => {
        window.testCalls.push({ command, args: JSON.parse(JSON.stringify(args ?? null, asSent)) });
        return answers[command] ? answers[command]() : core.invoke(command, args);
      };
      window.__TAURI__ = { ...window.__TAURI__, core: { ...core, invoke } };
    });
    await (await browser.$('[data-testid="storage-OneDrive"]')).click();
    await (await browser.$("button=Connect OneDrive")).click();
    await (await browser.$("button=Cancel")).waitForExist({ timeout: 5000 });
  });

  after(async function () {
    await browser.refresh();
  });

  const callsOf = (command) =>
    browser.execute((name) => window.testCalls.filter((call) => call.command === name).map((call) => call.args), command);

  const waitForCalls = (command, count) =>
    browser.waitUntil(async () => (await callsOf(command)).length >= count, {
      timeout: 10000,
      timeoutMsg: `${command} wasn't called ${count} times`,
    });

  it("lets the user correct the folder name after signing in", async function () {
    await browser.execute(() => {
      window.testPollAnswer = async () => ({ status: "completed", login: { type: "onedrive", token: "t" } });
    });
    await (await browser.$('//*[contains(text(),"connected successfully")]')).waitForExist({ timeout: 10000 });
    const submit = await browser.$('[data-testid="create-vault-submit"]');
    await submit.click();
    await waitForCalls("create_vault", 1);

    await (await browser.$('[data-testid="storage-cloud-folder"]')).setValue("second-vault");
    await (await browser.$('[data-testid="create-password-input"]')).setValue("storage-choice-test-pw");
    await clearMessages(browser);
    await submit.click();
    await waitForCalls("create_vault", 2);

    const login = { type: "onedrive", token: "t" };
    assert.deepStrictEqual(
      (await callsOf("create_vault")).map((args) => args.storage),
      ["arx-runa", "second-vault"].map((folder) => ({ kind: "cloud", login, bucket: "", folder })),
    );
  });

  it("removes a login that arrives after the user has cancelled", async function () {
    await browser.execute(() => {
      window.testPollAnswer = () => new Promise((resolve) => { window.testAnswerPoll = resolve; });
    });
    await browser.waitUntil(() => browser.execute(() => Boolean(window.testAnswerPoll)), { timeout: 10000 });
    await (await browser.$("button=Cancel")).click();
    await waitForCalls("cancel_oauth_setup", 1);
    await browser.execute(() => window.testAnswerPoll({ status: "needsDriveSelection", drives: [{ id: "1", label: "One" }] }));
    await waitForCalls("cancel_oauth_setup", 2);
    assert.ok(await (await browser.$("button=Connect OneDrive")).isExisting(), "the drives must not be shown");
  });

  it("stops when the user leaves the page", async function () {
    await (await browser.$("button=← Back")).click();
    await waitForCalls("cancel_oauth_setup", 1);
    const polls = (await callsOf("poll_oauth_setup")).length;
    await browser.pause(4500);
    assert.ok((await callsOf("poll_oauth_setup")).length <= polls + 1, "it still asks for an answer");
    // A crash would leave the window without a reaction.
    await (await browser.$('[data-testid="create-vault-button"]')).click();
    await (await browser.$('[data-testid="vault-name-input"]')).waitForExist({ timeout: 5000 });
  });
});
