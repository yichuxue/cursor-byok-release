import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { copyFileSync, cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { instrument, navigationReport } from "./navigation.mjs";
import { preparePreflight } from "./preflight.mjs";

assert.equal(process.platform, "darwin", "The AppKit fixture requires macOS.");
const mode = process.argv[3] ?? "--light";
assert.ok(process.argv.length >= 3 && process.argv.length <= 4 && ["--light", "--dark", "--timeline", "--benchmark", "--preflight"].includes(mode),
  "Usage: node support/appkit/run.mjs /path/to/nsh [--light|--dark|--timeline|--benchmark|--preflight]");
const cli = realpathSync(process.argv[2]);
const desktop = resolve(import.meta.dirname, "../../apps/desktop");
const project = mkdtempSync("/private/tmp/cursor-byok-appkit-");
const home = join(project, "home");
const temporary = join(project, "tmp");
mkdirSync(home, { mode: 0o700 });
mkdirSync(temporary, { mode: 0o700 });
console.log(`Isolated AppKit fixture and report: ${project}`);

const sandbox = `
  (version 1)
  (allow default)
  (deny network-outbound (remote ip "*:*"))
  (allow network-outbound (remote ip "localhost:*"))
  ${mode === "--preflight" ? `
  (deny file-read* (subpath (param "USER_HOME")))
  (allow file-read* (literal (param "CLI")) (subpath (param "RUNTIME")))` : ""}
  (deny file-write* (require-not (subpath (param "PROJECT"))))
  (allow file-write* (literal "/dev/null"))
`;

function nsh(args, stdio) {
  const result = spawnSync("/usr/bin/sandbox-exec", [
    "-D", `PROJECT=${project}`, "-D", `USER_HOME=${homedir()}`,
    "-D", `CLI=${cli}`, "-D", `RUNTIME=${resolve(cli, "../../runtime")}`,
    "-p", sandbox, cli, ...args,
  ], {
    cwd: project,
    env: { HOME: home, CFFIXED_USER_HOME: home, TMPDIR: `${temporary}/`, PATH: "/usr/bin:/bin:/usr/sbin:/sbin" },
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    if (stdio === "pipe") console.error(result.stdout, result.stderr);
    process.exit(result.status ?? 1);
  }
  return result;
}

const manifest = readFileSync(join(desktop, "ext/cursor-byok-native/Cargo.toml"), "utf8");
const version = manifest.match(/^nsh-core = "=(\d+\.\d+\.\d+)"$/m)?.[1];
assert.ok(version, "Pin nsh-core in the desktop manifest.");
const cliVersion = nsh(["--version"], "pipe").stdout.trim();
assert.equal(cliVersion.split(/\s+/)[1], version);
console.log(cliVersion);

const { version: appVersion, build, window, capabilities, theme, locales } = JSON.parse(readFileSync(join(desktop, "nsh.json"), "utf8"));
const metadata = {
  id: `dev.cursorbyok.appkit.test-${randomUUID()}`,
  name: "Cursor BYOK AppKit Fixture",
  version: appVersion, build, window: { ...window, defaultSize: window.minSize }, capabilities, theme, locales,
};
const testArgs = ["test", "--target", "macos", "--junit", "appkit.xml"];
if (mode === "--preflight") {
  const verify = preparePreflight(project, temporary, metadata);
  nsh([...testArgs, "--filter", "AppKit preflight", "Preflight.test.tsx"], "inherit");
  verify();
  assert.match(readFileSync(join(project, "appkit.xml"), "utf8"), /tests="3" failures="0" errors="0" skipped="0"/);
  console.log("AppKit preflight passed with an empty private data directory.");
  process.exit(0);
}
writeFileSync(join(project, "nsh.json"), JSON.stringify(metadata));
for (const path of ["icons", "assets", "locales", "theme.json"]) {
  cpSync(join(desktop, path), join(project, path), { recursive: true });
}
for (const folder of ["src/fixtures", "src/screens", "src/shell", "src/ui"]) {
  mkdirSync(join(project, folder), { recursive: true });
  for (const file of readdirSync(join(desktop, folder))) {
    if (/\.tsx?$/.test(file)) copyFileSync(join(desktop, folder, file), join(project, folder, file));
  }
}
writeFileSync(join(project, "App.tsx"), 'import "./src/fixtures/Desktop";\n');
if (mode === "--benchmark") {
  for (const file of ["Timing.ts", "Navigation.test.tsx"]) {
    copyFileSync(join(import.meta.dirname, file), join(project, file));
  }
  const sources = instrument(path => readFileSync(join(project, path), "utf8"));
  for (const [path, source] of sources) writeFileSync(join(project, path), source);
  const { stdout, stderr } = nsh([...testArgs, "--verbose", "Navigation.test.tsx"], "pipe");
  const output = `${stdout}\n${stderr}`;
  writeFileSync(join(project, "navigation.log"), output);
  const report = navigationReport(output);
  writeFileSync(join(project, "navigation.json"), JSON.stringify({ cliVersion, appVersion, ...report }, null, 2));
  console.log("AppKit fixture, press handler to data layout and next frame callback (ms)");
  console.log(JSON.stringify(report.byPage, null, 2));
} else {
  copyFileSync(join(import.meta.dirname, "Desktop.test.tsx"), join(project, "Desktop.test.tsx"));
  const calls = join(project, "src/screens/Calls.tsx");
  const callSource = readFileSync(calls, "utf8");
  const dialogHandler = /(<Dialog testID="call-details-dialog"[^>]*?)onOpenChange=\{props\.close\}/g;
  assert.equal([...callSource.matchAll(dialogHandler)].length, 1, "Expected one call details dialog close handler");
  writeFileSync(calls, callSource.replace(dialogHandler, `$1onOpen={() => console.log("APPKIT_CALL_DIALOG=open:true")}
    onOpenChange={event => {
      console.log("APPKIT_CALL_DIALOG=" + event.reason + ":" + event.open);
      props.close();
    }}`));
  const { stdout, stderr } = nsh([...testArgs, "--verbose", "--filter", `AppKit ${mode.slice(2)} `, "Desktop.test.tsx"], "pipe");
  const output = `${stdout}\n${stderr}`;
  const events = [...output.matchAll(/APPKIT_CALL_DIALOG=(\w+:(?:true|false))/g)].map(match => match[1]);
  const openings = mode === "--timeline" ? 10 : 6;
  assert.deepEqual(events, Array.from({ length: openings }, () => ["open:true", "cancel:false"]).flat());
  console.log(output.split("\n").filter(line => line.includes("✓ Desktop.test.tsx") || line.includes("passed, 0 failed")).join("\n"));
  console.log(`Verified ${openings} call detail openings, each closed by Escape.`);
  const report = readFileSync(join(project, "appkit.xml"), "utf8");
  if (mode === "--timeline") {
    assert.match(report, /<testsuites [^>]*tests="1" failures="0" errors="0" skipped="0"/);
  } else {
    assert.match(report, /<testsuites [^>]*tests="6" failures="0" errors="0" skipped="0"/);
    const suffix = mode === "--dark" ? "-dark" : "";
    const views = ["overview", "calls", "models", "settings", "guide", "global-pricing", "model-limits", "model-test", "attempt-limit"];
    const expected = ["zh-CN", "en-US", "pt-BR"].flatMap(locale => views.map(view => `${locale}-${view}${suffix}.png`));
    assert.deepEqual(readdirSync(project).filter(file => file.endsWith(".png")).sort(), expected.sort());
    console.log(`Verified six ${mode.slice(2)} cases and ${expected.length} screenshots.`);
  }
}
