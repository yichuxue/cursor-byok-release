import assert from "node:assert/strict";
import { execFileSync, fork } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { chmodSync, copyFileSync, cpSync, lstatSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkHostDependencies, enableTestMount, isolatedRunner, prepareBuild } from "./native-build.mjs";
import { checkPrivateDirectory, prepareGuard, preparePreflight } from "./preflight.mjs";

const desktop = resolve(import.meta.dirname, "../../apps/desktop");
const sources = ["App.tsx", "nsh.json", "nsh.lock", "icons", "assets", "theme.json", "locales", "src/screens", "src/shell", "src/ui"];

function copyDesktop(from, to) {
  for (const name of sources) {
    cpSync(join(from, name), join(to, name), { recursive: true, filter(path) {
      assert.ok(!lstatSync(path).isSymbolicLink(), `Unexpected link in ${name}`);
      return true;
    } });
  }
}

function setup(project) {
  checkPrivateDirectory(project);
  const app = join(project, "apps/desktop");
  checkPrivateDirectory(app);
  const temporary = mkdtempSync(join(app, "tmp-"));
  const home = mkdtempSync(join(app, "home-"));
  checkPrivateDirectory(home);
  const metadata = JSON.parse(readFileSync(join(project, "frozen/nsh.json"), "utf8"));
  metadata.id = `dev.cursorbyok.appkit.test-${randomUUID()}`;
  assert.deepEqual(metadata.dependencies, { "cursor-byok-native": { path: "ext/cursor-byok-native" } });
  return { app, home, temporary, metadata };
}

export function verifyNativeHost(project, run, cli) {
  const { app, home, temporary, metadata } = setup(project);
  copyFileSync(join(project, "frozen/nsh.lock"), join(app, "nsh.lock"));
  const verify = preparePreflight(app, temporary, metadata);
  run(cli, ["test", "--target", "macos", "--junit", "host.xml", "--filter", "AppKit preflight", "Preflight.test.tsx"], { home, temporary });
  verify();
  assert.match(readFileSync(join(app, "host.xml"), "utf8"), /tests="3" failures="0" errors="0" skipped="0"/);
  console.log("Native host preflight passed.");
}

function desktopTest(project, run, cli, name, filter, report, supplier) {
  const { app, home, temporary, metadata } = setup(project);
  assert.match(readFileSync(join(app, "host.xml"), "utf8"), /tests="3" failures="0" errors="0" skipped="0"/);
  copyDesktop(join(project, "frozen"), app);
  for (const file of [name, "Isolation.tsx", "Database.ts"]) {
    copyFileSync(join(import.meta.dirname, file), join(app, file));
  }
  if (supplier) writeFileSync(join(app, "Supplier.ts"), `export const supplier = ${JSON.stringify(supplier)};\n`);
  metadata.window.defaultSize = metadata.window.minSize;
  metadata.capabilities.fs = { read: ["${dataDir}"] };
  writeFileSync(join(app, "nsh.json"), JSON.stringify(metadata));
  const verify = prepareGuard(app, temporary, metadata.id, "DesktopEntry");
  run(cli, ["test", "--target", "macos", "--junit", report, "--filter", filter, name], { home, temporary });
  verify();
  assert.match(readFileSync(join(app, report), "utf8"), /tests="1" failures="0" errors="0" skipped="0"/);
  assert.deepEqual(readFileSync(join(project, "frozen/App.tsx")), readFileSync(join(app, "App.tsx")));
}

export function verifyNativeApp(project, run, cli) {
  desktopTest(project, run, cli, "Native.test.tsx", "AppKit native empty", "native.xml");
  console.log("Native empty database test passed.");
}

export async function verifyNativeModel(project, run, cli) {
  await modelTest(project, run, cli, "cancel", 0);
  await modelTest(project, run, cli, "model", 1);
}

async function modelTest(project, run, cli, name, sends) {
  const supplier = fork(join(import.meta.dirname, "supplier.mjs"), [], { env: {}, execArgv: [], cwd: project });
  const receive = () => once(supplier, "message", { signal: AbortSignal.timeout(5000) });
  try {
    const [{ url }] = await receive();
    assert.match(url, /^http:\/\/127\.0\.0\.1:\d+$/);
    desktopTest(project, run, cli, "NativeModel.test.tsx", `AppKit native ${name}`, `${name}.xml`, url);
    const report = receive();
    supplier.send("finish");
    const [counts] = await report;
    console.log(JSON.stringify({ name, ...counts }));
    assert.deepEqual(counts, { catalog: 1, sends, invalid: 0 });
  } finally {
    if (supplier.connected) supplier.disconnect();
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  assert.equal(process.platform, "darwin");
  assert.equal(process.argv.length, 4, "Usage: node support/appkit/native.mjs /path/to/nsh /path/to/rust-toolchain");
  const cli = realpathSync(process.argv[2]);
  execFileSync(process.execPath, [join(import.meta.dirname, "run.mjs"), cli, "--preflight"], { stdio: "inherit" });
  const project = mkdtempSync("/private/tmp/cursor-byok-native-");
  console.log(`Private native workspace: ${project}`);
  prepareBuild(project);
  copyDesktop(desktop, join(project, "frozen"));
  chmodSync(join(project, "apps/desktop"), 0o700);
  const run = isolatedRunner(project, process.argv[3], cli);
  const lock = join(project, "apps/desktop/.nsh/rust/Cargo.lock");
  const original = readFileSync(lock);
  checkHostDependencies(run);
  verifyNativeHost(project, run, cli);
  verifyNativeApp(project, run, cli);
  enableTestMount(project);
  await verifyNativeModel(project, run, cli);
  assert.ok(readFileSync(lock).equals(original), "NSH changed the locked dependencies");
}
