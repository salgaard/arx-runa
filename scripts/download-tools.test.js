// Run with: node --test scripts/download-tools.test.js

const assert = require("node:assert");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { after, before, test } = require("node:test");
const { download, replaceProgram } = require("./download-tools.js");

const CONTENTS = "the real program";
const CHECKSUM = crypto.createHash("sha256").update(CONTENTS).digest("hex");

let server;
let url;

before(async () => {
  server = http.createServer((request, response) => {
    response.statusCode = request.url === "/tool.zip" ? 200 : 404;
    response.end(CONTENTS);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  url = `http://127.0.0.1:${server.address().port}`;
});

after(() => server.close());

test("a file with the expected checksum is downloaded", async () => {
  assert.strictEqual((await download(`${url}/tool.zip`, CHECKSUM)).toString(), CONTENTS);
});

test("a file with another checksum is refused", async () => {
  const wrong = CHECKSUM.replace(/^./, (first) => (first === "0" ? "1" : "0"));
  await assert.rejects(download(`${url}/tool.zip`, wrong), /wrong checksum/);
});

test("a file without a checksum in tools.json is refused", async () => {
  await assert.rejects(download(`${url}/tool.zip`, undefined), /wrong checksum/);
});

test("an error page is refused", async () => {
  await assert.rejects(download(`${url}/missing.zip`, CHECKSUM), /answers 404/);
});

// Cargo only puts a new rclone next to the app if the file is newer than the last build. An archive has the
// date on which the program was made.
test("a replaced program is newer than the last build", (context) => {
  const folder = fs.mkdtempSync(path.join(os.tmpdir(), "arx-runa-tools-test-"));
  context.after(() => fs.rmSync(folder, { recursive: true }));
  const source = path.join(folder, "unpacked");
  const destination = path.join(folder, "bin", "program");
  const lastBuild = new Date(Date.now() - 60_000);
  fs.mkdirSync(path.dirname(destination));
  fs.writeFileSync(destination, "old version");
  fs.writeFileSync(source, "new version");
  fs.utimesSync(source, new Date("2020-01-01"), new Date("2020-01-01"));

  replaceProgram(source, destination);

  assert.strictEqual(fs.readFileSync(destination, "utf8"), "new version");
  assert.ok(fs.statSync(destination).mtime > lastBuild);
});
