import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { checkPrivateDirectory } from "../appkit/preflight.mjs";
import { previewID, verifyPreview } from "./preview-macos.mjs";

assert.equal(process.platform, "darwin");
assert.equal(process.argv.length, 5, "Run preview-macos.mjs --check to build and verify a preview");
const [, , , archive, guide] = process.argv;
assert.equal(archive, "Cursor-BYOK-Preview-macos-arm64.zip");
assert.equal(guide, "README.txt");
const bundle = realpathSync(process.argv[2]);
const output = dirname(bundle);
assert.equal(dirname(output), realpathSync(resolve(import.meta.dirname, "../../target")));
assert.match(basename(output), /^byok-preview\.[a-zA-Z0-9]{6}$/);
assert.equal(basename(bundle), "Cursor BYOK Preview.app");
verifyPreview(bundle);
const migrations = readdirSync(resolve(import.meta.dirname, "../../server/migrations"))
  .filter(name => name.endsWith(".sql")).map(name => Number.parseInt(name, 10));
const scratch = mkdtempSync("/private/tmp/byok-preview.");
checkPrivateDirectory(scratch);
const copy = join(scratch, basename(bundle));
execFileSync("/usr/bin/ditto", ["-x", "-k", join(output, archive), scratch]);
const attachments = [guide, "supplier.mjs"];
assert.deepEqual(readdirSync(scratch).sort(), [basename(bundle), ...attachments].sort());
for (const file of attachments) {
  assert.ok(readFileSync(join(output, file)).equals(readFileSync(join(scratch, file))));
}
const executable = verifyPreview(copy);
const home = join(scratch, "home");
const temporary = join(scratch, "temp");
const installed = join(scratch, "installed");
for (const dir of [home, temporary, installed]) mkdirSync(dir, { mode: 0o700 });
const support = join(home, "Library/Application Support");
const database = join(support, previewID, "gateway/cursor-byok.db");
const sandbox = `
  (version 1)
  (allow default)
  (deny network-outbound (remote ip "*:*"))
  (deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc")
    (global-name "com.apple.secd") (global-name "com.apple.security.KeychainCircle.KeychainCircleService"))
  (deny file-read* (subpath (param "USER_HOME")))
  (deny file-write* (subpath (param "APP")))
  (deny file-write* (require-not (subpath (param "SCRATCH"))))
  (allow file-write* (literal "/dev/null"))
`;

function checkDatabase() {
  assert.deepEqual(readdirSync(installed), []);
  assert.ok(!existsSync(join(support, "dev.cursorbyok.desktop")));
  if (!existsSync(database)) return false;
  checkPrivateDirectory(dirname(database));
  const query = `
    SELECT count(*), max(version), sum(success) FROM _sqlx_migrations;
    SELECT (SELECT count(*) FROM model_channels), (SELECT count(*) FROM llm_calls),
      (SELECT count(*) FROM llm_call_attempts);
    PRAGMA quick_check;
    PRAGMA foreign_key_check;
  `;
  let result;
  try {
    result = execFileSync("/usr/bin/sqlite3", ["-init", "/dev/null", "-readonly", database, query], {
      encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], env: { HOME: home }, timeout: 2000,
    });
  } catch (error) {
    if (/no such table|database is locked/.test(error.stderr)) return false;
    throw error;
  }
  if (Number.parseInt(result, 10) < migrations.length) return false;
  assert.equal(result.trim(), `${migrations.length}|${Math.max(...migrations)}|${migrations.length}\n0|0|0\nok`);
  return true;
}

async function launch(round) {
  const child = spawn("/usr/bin/sandbox-exec", [
    "-D", `USER_HOME=${realpathSync(homedir())}`, "-D", `APP=${copy}`, "-D", `SCRATCH=${scratch}`,
    "-p", sandbox, executable,
  ], {
    cwd: scratch, stdio: ["ignore", "ignore", "inherit"],
    env: {
      HOME: home, CFFIXED_USER_HOME: home, TMPDIR: `${temporary}/`, CURSOR_DATA_DIR: installed,
      PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
    },
  });
  const exit = once(child, "exit");
  let opened = false;
  try {
    for (let attempt = 0; attempt < 100; attempt++) {
      await delay(150);
      assert.ok(child.exitCode === null && child.signalCode === null,
        `Preview exited during startup (${child.signalCode ?? child.exitCode})`);
      if (!checkDatabase()) continue;
      const files = spawnSync("/usr/sbin/lsof", ["-nP", "-a", "-p", String(child.pid), "-Fn", database], {
        encoding: "utf8", timeout: 3000,
      });
      if (files.error) throw files.error;
      if (files.status === 1 && !files.stderr) continue;
      assert.equal(files.status, 0);
      assert.ok(files.stdout.split("\n").includes(`n${database}`));
      opened = true;
      break;
    }
    assert.ok(opened, "Preview did not open and migrate the isolated database");
    await delay(1000);
    assert.ok(child.exitCode === null && child.signalCode === null, "Preview closed after opening the database");
  } finally {
    const stopped = child.kill("SIGTERM");
    const limit = setTimeout(() => child.kill("SIGKILL"), 3000);
    const [code, signal] = await exit;
    clearTimeout(limit);
    if (stopped) assert.ok(signal === "SIGTERM" || code === 0, `Unexpected exit (${signal ?? code})`);
  }
  assert.ok(checkDatabase());
  console.log(JSON.stringify({ round, previewID, migrations: migrations.length, latest: Math.max(...migrations),
    openDatabase: true, installedDirectoryEmpty: true, channels: 0, calls: 0, attempts: 0 }));
}

console.log(`Isolated preview data: ${scratch}`);
await launch(1);
await launch(2);
