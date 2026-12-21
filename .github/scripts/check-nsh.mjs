import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";

const manifest = process.argv[2] ?? "apps/desktop/Cargo.toml";
const { packages } = JSON.parse(execFileSync("cargo", [
  "metadata", "--format-version", "1", "--no-deps", "--offline", "--locked", "--manifest-path", manifest,
], { encoding: "utf8" }));
const desktop = packages.find(pkg => pkg.name === "nsh-app-cursor-byok");
assert.ok(desktop, `${manifest} must define package nsh-app-cursor-byok`);
const dependencies = desktop.dependencies.filter(dep => dep.name.startsWith("nsh-"));
const version = dependencies.find(dep => dep.name === "nsh-core")?.req.match(/^=(\d+\.\d+\.\d+)$/)?.[1];
assert.ok(version, `${manifest} must pin nsh-core to an exact version`);
for (const { name, req } of dependencies) {
  assert.equal(req, `=${version}`, `${manifest}: ${name} must match nsh-core ${version}`);
}

const cli = spawnSync("nsh", ["--version"], { encoding: "utf8" });
if (cli.status !== 0 || cli.stdout.trim().split(/\s+/)[1] !== version) {
  console.error(`Expected nsh ${version}, found ${cli.stdout?.trim() || "no working nsh on PATH"}.`);
  console.error(`Install the CLI from https://github.com/longbridge/nsh/releases/tag/v${version}`);
  process.exit(1);
}
console.log(cli.stdout.trim());
