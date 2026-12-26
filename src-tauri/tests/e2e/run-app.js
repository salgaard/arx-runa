// Opens the built app with an unlocked test vault and takes screenshots.
//
//   node run-app.js <output-folder> [steps.js]
//
// Without steps it takes one screenshot of every page. A steps file gets the same helpers:
//
//   module.exports = async ({ browser, screenshot, openPage, answerFileDialog }) => {
//     await openPage("/settings");
//     await screenshot("settings");
//   };
//
// Builds the app first, like the e2e tests. E2E_SKIP_BUILD=1 reuses the last build.
// The test vault is removed again at the end.

const fs = require("fs");
const net = require("net");
const path = require("path");
const { spawn } = require("child_process");
const { remote } = require("webdriverio");
const { application, tauriDriverBin, buildApp } = require("./helpers/app");
const { cleanupTestVaults, createAndUnlockVault, dismissDemoWarning } = require("./helpers/vault");

// Not the ports the e2e tests use, so the two don't collide.
const DRIVER_PORT = 4454;
const NATIVE_DRIVER_PORT = 4455;

const PAGES = {
  vault: "/",
  destinations: "/destinations",
  contacts: "/contacts",
  shares: "/shares",
  settings: "/settings",
};

/** Waits until something listens on the port. */
async function waitForPort(port) {
  for (let attempt = 0; attempt < 50; attempt++) {
    const open = await new Promise((resolve) => {
      const socket = net.connect(port, "127.0.0.1");
      socket.once("connect", () => { socket.destroy(); resolve(true); });
      socket.once("error", () => resolve(false));
    });
    if (open) return;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`tauri-driver didn't start on port ${port}`);
}

async function main() {
  const [outputArgument, stepsArgument] = process.argv.slice(2);
  if (!outputArgument) {
    throw new Error("Usage: node run-app.js <output-folder> [steps.js]");
  }
  const outputFolder = path.resolve(outputArgument);
  const steps = stepsArgument ? require(path.resolve(stepsArgument)) : null;
  fs.mkdirSync(outputFolder, { recursive: true });

  cleanupTestVaults();
  buildApp();

  const driver = spawn(
    tauriDriverBin,
    ["--port", String(DRIVER_PORT), "--native-port", String(NATIVE_DRIVER_PORT)],
    { stdio: "ignore" },
  );
  let browser;

  const screenshot = async (name) => {
    const file = path.join(outputFolder, `${name}.png`);
    await browser.saveScreenshot(file);
    console.log(`Screenshot: ${file}`);
  };
  const openPage = async (address) => {
    const link = await browser.$(`header a[href="${address}"]`);
    await link.waitForClickable({ timeout: 10000 });
    await link.click();
    // Lists load after the page is shown.
    await browser.pause(700);
  };
  // The operating system's dialogs can't be clicked from here, so they are replaced in the window.
  const answerFileDialog = async (chosenPath) => {
    await browser.execute((answer) => {
      const choose = async () => answer;
      window.__TAURI_PLUGIN_DIALOG__ = { ...window.__TAURI_PLUGIN_DIALOG__, open: choose, save: choose };
    }, chosenPath);
  };

  try {
    await waitForPort(DRIVER_PORT);
    browser = await remote({
      hostname: "127.0.0.1",
      port: DRIVER_PORT,
      logLevel: "error",
      capabilities: { "tauri:options": { application } },
    });

    if (!steps) {
      const createButton = await browser.$('[data-testid="create-vault-button"]');
      await createButton.waitForExist({ timeout: 30000 });
      await dismissDemoWarning(browser);
      await screenshot("vault-picker");
    }
    await createAndUnlockVault(browser);

    if (steps) {
      try {
        await steps({ browser, screenshot, openPage, answerFileDialog });
      } catch (error) {
        await screenshot("failed");
        throw error;
      }
    } else {
      for (const [name, address] of Object.entries(PAGES)) {
        await openPage(address);
        await screenshot(name);
      }
    }
  } finally {
    await browser?.deleteSession().catch(() => {});
    driver.kill();
    cleanupTestVaults();
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
