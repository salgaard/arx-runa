// Where the built app and the driver are, and how the app is built for the e2e tests.

const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");

const isWin = os.platform() === "win32";
const profile = process.env.E2E_RELEASE ? "release" : "debug";

// Root of the workspace (four levels up from src-tauri/tests/e2e/helpers).
const workspaceRoot = path.resolve(__dirname, "../../../..");

// A debug build keeps its files here instead of in the folder with the developer's own vaults.
// The driver and the app inherit the variable. Release builds ignore it.
const testDataDirectory = process.env.E2E_RELEASE
  ? null
  : path.join(workspaceRoot, "target", "e2e-data");
if (testDataDirectory) process.env.ARX_RUNA_DATA_DIR = testDataDirectory;

const application = path.join(
  workspaceRoot,
  "target",
  profile,
  `arx-runa${isWin ? ".exe" : ""}`,
);

const tauriDriverBin = path.resolve(
  os.homedir(),
  ".cargo",
  "bin",
  `tauri-driver${isWin ? ".exe" : ""}`,
);

/**
 * Builds the app, unless E2E_SKIP_BUILD is set.
 *
 * Uses `cargo tauri build --debug --no-bundle` which runs Trunk to embed the
 * frontend WASM bundle into the binary. Plain `cargo build` is not sufficient
 * — without the embedded frontend the app crashes on startup.
 */
function buildApp() {
  if (process.env.E2E_SKIP_BUILD) {
    console.log("E2E_SKIP_BUILD set — skipping cargo tauri build");
    return;
  }
  const buildArgs = ["tauri", "build", "--config", "src-tauri/tauri.conf.dev.json"];
  if (!process.env.E2E_RELEASE) buildArgs.push("--debug");
  buildArgs.push("--no-bundle");
  console.log(`Building app: cargo ${buildArgs.join(" ")}`);
  const result = spawnSync("cargo", buildArgs, {
    cwd: workspaceRoot,
    stdio: "inherit",
    shell: isWin,
  });
  if (result.status !== 0) {
    console.error("cargo tauri build failed");
    process.exit(result.status ?? 1);
  }
}

module.exports = { application, tauriDriverBin, testDataDirectory, buildApp };
