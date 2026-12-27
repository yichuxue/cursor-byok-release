import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./check-nsh.mjs", import.meta.url));
const core = { name: "nsh-core", req: "=1.12.3" };
const base = { name: "nsh-base", req: "=1.12.3" };
const desktop = (...dependencies) => ({ name: "nsh-app-cursor-byok", dependencies });
const other = { name: "other", dependencies: [{ name: "nsh-core", req: "=0.8.0" }] };

// Preload stubs only in the child so the real check runs without Cargo, NSH or shell wrappers.
const stubs = `
  import assert from "node:assert/strict";
  import childProcess from "node:child_process";
  import { syncBuiltinESMExports } from "node:module";

  const { manifest, packages, cli } = JSON.parse(process.env.FIXTURE);
  childProcess.execFileSync = (command, args) => {
    assert.equal(command, "cargo");
    assert.deepEqual(args, [
      "metadata", "--format-version", "1", "--no-deps", "--offline", "--locked", "--manifest-path", manifest,
    ]);
    return JSON.stringify({ packages });
  };
  childProcess.spawnSync = (command, args) => {
    assert.ok(cli, "invalid dependencies must fail before checking the CLI");
    assert.equal(command, "nsh");
    assert.deepEqual(args, ["--version"]);
    return cli;
  };
  syncBuiltinESMExports();
`;

function runCheck({ manifest, packages = [desktop(core, base)], cli }) {
  const args = ["--import", `data:text/javascript,${encodeURIComponent(stubs)}`, script];
  if (manifest) args.push(manifest);
  const result = spawnSync(process.execPath, args, {
    encoding: "utf8",
    env: {
      PATH: "",
      FIXTURE: JSON.stringify({ manifest: manifest ?? "apps/desktop/Cargo.toml", packages, cli }),
    },
  });
  assert.ifError(result.error);
  return result;
}

test("the default manifest checks only the desktop package's nsh-* pins and prints the matching CLI build", () => {
  const result = runCheck({
    packages: [other, desktop(base, { name: "serde", req: "^1" }, core)],
    cli: { status: 0, stdout: "nsh 1.12.3 (24aaed6)\r\n" },
  });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout.trim(), "nsh 1.12.3 (24aaed6)");
  assert.equal(result.stderr, "");
});

const pinError = "must pin nsh-core to an exact version";
for (const [reason, packages, diagnostic] of [
  ["missing desktop package", [other], "must define package nsh-app-cursor-byok"],
  ["missing nsh-core", [desktop(base)], pinError],
  ["caret requirement", [desktop({ ...core, req: "^1.12.3" })], pinError],
  ["partial pin", [desktop({ ...core, req: "=1.12" })], pinError],
  ["prerelease pin", [desktop({ ...core, req: "=1.12.3-rc.1" })], pinError],
  ["unlocked nsh-base", [desktop(core, { ...base, req: "^1.12.3" })], "nsh-base must match nsh-core 1.12.3"],
  [
    "a mismatched nsh-* pin beyond nsh-base",
    [desktop(core, base, { name: "nsh-js", req: "=1.12.4" })],
    "nsh-js must match nsh-core 1.12.3",
  ],
]) {
  test(`rejects ${reason} before invoking nsh`, () => {
    const manifest = "custom desktop/Cargo.toml";
    const result = runCheck({ manifest, packages });
    assert.equal(result.status, 1, result.stderr);
    assert.ok(result.stderr.includes(manifest), result.stderr);
    assert.ok(result.stderr.includes(diagnostic), result.stderr);
  });
}

for (const [reason, cli, found] of [
  ["missing executable", { status: null, stdout: null }, "no working nsh on PATH"],
  ["missing version in successful output", { status: 0, stdout: "nsh\n" }, "nsh"],
  ["different version", { status: 0, stdout: "nsh 1.12.30\n" }, "nsh 1.12.30"],
  ["failed command despite matching output", { status: 2, stdout: "nsh 1.12.3\n" }, "nsh 1.12.3"],
]) {
  test(`rejects CLI with ${reason} and points to the pinned release`, () => {
    const result = runCheck({ cli });
    assert.equal(result.status, 1, result.stderr);
    assert.equal(result.stdout, "");
    assert.ok(result.stderr.includes(`Expected nsh 1.12.3, found ${found}.`), result.stderr);
    assert.ok(result.stderr.includes("https://github.com/longbridge/nsh/releases/tag/v1.12.3"), result.stderr);
  });
}
