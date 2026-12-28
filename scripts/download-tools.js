// Downloads the tools that the app is built with, in the versions that the CI and the releases use.
//
//   node scripts/download-tools.js rclone [trunk] [wasm-bindgen] [tauri-cli]
//
// rclone goes in src-tauri/bin, and the build puts it in the app. The others go in cargo's bin folder.
//
// Nothing is unpacked before its checksum matches the one in tools.json. To update a tool, change its
// version and its checksums there. The checksums are in the tool's release on GitHub. The version of
// wasm-bindgen comes from Cargo.lock, so there it only needs checksums.

const crypto = require("crypto");
const fs = require("fs");
const os = require("os");
const path = require("path");
const { execFileSync } = require("child_process");
const tools = require("./tools.json");

const REPO_FOLDER = path.join(__dirname, "..");
const RCLONE_FOLDER = path.join(REPO_FOLDER, "src-tauri", "bin");
const CARGO_FOLDER = path.join(process.env.CARGO_HOME || path.join(os.homedir(), ".cargo"), "bin");
const SUFFIX = process.platform === "win32" ? ".exe" : "";

// What Rust and Tauri call each system, and what rclone calls it.
const SYSTEMS = {
  "darwin-arm64": { target: "aarch64-apple-darwin", rcloneName: "osx-arm64" },
  "darwin-x64": { target: "x86_64-apple-darwin", rcloneName: "osx-amd64" },
  "linux-arm64": { target: "aarch64-unknown-linux-gnu", rcloneName: "linux-arm64" },
  "linux-x64": { target: "x86_64-unknown-linux-gnu", rcloneName: "linux-amd64" },
  "win32-x64": { target: "x86_64-pc-windows-msvc", rcloneName: "windows-amd64" },
};

/** Downloads a file, and throws if it doesn't have the expected checksum. */
async function download(url, expected) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url} answers ${response.status}`);
  const contents = Buffer.from(await response.arrayBuffer());
  const actual = crypto.createHash("sha256").update(contents).digest("hex");
  if (actual !== expected) {
    throw new Error(`${url} has the wrong checksum: ${actual} instead of ${expected}`);
  }
  return contents;
}

function unpack(archive, folder) {
  if (process.platform === "win32") {
    // With its full path, because the tar of Git can't open zip files.
    const tar = path.join(process.env.SystemRoot, "System32", "tar.exe");
    execFileSync(tar, ["-xf", archive, "-C", folder]);
  } else if (archive.endsWith(".zip")) {
    execFileSync("unzip", ["-q", archive, "-d", folder]);
  } else {
    execFileSync("tar", ["-xzf", archive, "-C", folder]);
  }
}

/** Copies a program to its place, instead of the version that may be there. */
function replaceProgram(source, destination) {
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  // Not written over the old one: macOS stops a program that was changed after it ran.
  fs.rmSync(destination, { force: true });
  fs.copyFileSync(source, destination);
  fs.chmodSync(destination, 0o755);
  // The copy can get the date from the archive. Cargo then sees no change, and the app keeps the old rclone.
  fs.utimesSync(destination, new Date(), new Date());
}

/** Installs the program at `pathInArchive`, if the archive has the expected checksum. */
async function install(url, checksum, pathInArchive, destination) {
  const contents = await download(url, checksum);
  const folder = fs.mkdtempSync(path.join(os.tmpdir(), "arx-runa-tools-"));
  try {
    const archive = path.join(folder, path.basename(url));
    fs.writeFileSync(archive, contents);
    unpack(archive, folder);
    replaceProgram(path.join(folder, pathInArchive), destination);
  } finally {
    fs.rmSync(folder, { recursive: true, force: true });
  }
  console.log(`${path.basename(url)} (${checksum})\n  -> ${destination}`);
}

async function installRclone({ target, rcloneName }) {
  const { version, checksums } = tools.rclone;
  const folder = `rclone-v${version}-${rcloneName}`;
  const destination = path.join(RCLONE_FOLDER, `rclone-${target}${SUFFIX}`);
  await install(
    `https://github.com/rclone/rclone/releases/download/v${version}/${folder}.zip`,
    checksums[rcloneName],
    `${folder}/rclone${SUFFIX}`,
    destination,
  );
  return destination;
}

/** The app for macOS runs on both kinds of processor, so its build needs rclone for each, and for both. */
async function installRcloneForMac() {
  const programs = [
    await installRclone(SYSTEMS["darwin-arm64"]),
    await installRclone(SYSTEMS["darwin-x64"]),
  ];
  const universal = path.join(RCLONE_FOLDER, "rclone-universal-apple-darwin");
  fs.rmSync(universal, { force: true });
  execFileSync("lipo", ["-create", "-output", universal, ...programs]);
}

/** Installs a tool from the release at `releaseUrl`, which has an archive for each system. */
async function installCargoTool(tool, program, releaseUrl, { target }) {
  const { checksums } = tools[tool];
  const archive = Object.keys(checksums).find((name) => name.startsWith(`${program}-${target}.`));
  if (!archive) throw new Error(`tools.json has no ${tool} for ${target}`);
  const file = `${program}${SUFFIX}`;
  await install(`${releaseUrl}/${archive}`, checksums[archive], file, path.join(CARGO_FOLDER, file));
}

/**
 * Installs wasm-bindgen, which writes the code of the app's window, in the version from Cargo.lock.
 * Trunk uses it if it has that version. Otherwise Trunk downloads it itself and doesn't check it, except
 * in the CI and the releases: there it stops (setup-frontend/action.yml).
 */
async function installWasmBindgen({ target }) {
  const lock = fs.readFileSync(path.join(REPO_FOLDER, "Cargo.lock"), "utf8");
  const [, version] = lock.match(/^name = "wasm-bindgen"\r?\nversion = "(.+)"/m);
  // The one for Linux is made with musl, so it doesn't need the system's C library.
  const folder = `wasm-bindgen-${version}-${target.replace("linux-gnu", "linux-musl")}`;
  const archive = `${folder}.tar.gz`;
  const checksum = tools["wasm-bindgen"].checksums[archive];
  if (!checksum) {
    throw new Error(`Cargo.lock has wasm-bindgen ${version}, but tools.json has no ${archive}`);
  }
  const file = `wasm-bindgen${SUFFIX}`;
  await install(
    `https://github.com/wasm-bindgen/wasm-bindgen/releases/download/${version}/${archive}`,
    checksum,
    `${folder}/${file}`,
    path.join(CARGO_FOLDER, file),
  );
}

const INSTALLERS = {
  rclone: process.platform === "darwin" ? installRcloneForMac : installRclone,
  trunk: (system) => {
    const url = `https://github.com/trunk-rs/trunk/releases/download/v${tools.trunk.version}`;
    return installCargoTool("trunk", "trunk", url, system);
  },
  "wasm-bindgen": installWasmBindgen,
  "tauri-cli": (system) => {
    const { version } = tools["tauri-cli"];
    const url = `https://github.com/tauri-apps/tauri/releases/download/tauri-cli-v${version}`;
    return installCargoTool("tauri-cli", "cargo-tauri", url, system);
  },
};

async function main(names) {
  if (names.length === 0 || names.some((name) => !Object.hasOwn(INSTALLERS, name))) {
    throw new Error(`Choose one or more of: ${Object.keys(INSTALLERS).join(" ")}`);
  }
  const system = SYSTEMS[`${process.platform}-${process.arch}`];
  if (!system) throw new Error(`Not made for ${process.platform} on ${process.arch}`);
  for (const name of names) await INSTALLERS[name](system);
}

if (require.main === module) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error);
    process.exit(1);
  });
}

module.exports = { download, replaceProgram };
