import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const root = new URL("../../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root), "utf8");

const cargoToml = read("apps/desktop/Cargo.toml");
const version = cargoToml.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
assert.ok(version, "apps/desktop/Cargo.toml must declare package.version");
assert.match(version, /^\d+\.\d+\.\d+$/, "desktop version must be stable SemVer");

assert.equal(
  read(`.github/release-notes/${version}.md`).split(/\r?\n/, 1)[0],
  `# Cursor BYOK v${version}`,
  "release notes must exist and match the desktop version",
);

assert.equal(
  read("Cargo.lock").match(/name = "cursor-byok-desktop"\nversion = "([^"]+)"/)?.[1],
  version,
  `Cargo.lock desktop package version must match ${version}`,
);

const endpointsMatch = cargoToml.match(/^updater_endpoints\s*=\s*(\[[^\]]*\])/m)?.[1];
assert.ok(endpointsMatch, "apps/desktop/Cargo.toml must declare updater_endpoints");
const endpoints = JSON.parse(endpointsMatch);
assert.equal(endpoints.length, 1, "exactly one updater endpoint is required");

const endpoint = new URL(endpoints[0]);
assert.equal(endpoint.protocol, "https:", "updater endpoint must use HTTPS");
assert.equal(endpoint.pathname, "/latest.json", "updater endpoint must point at /latest.json");
assert.equal(
  endpoint.username + endpoint.password + endpoint.search + endpoint.hash,
  "",
  "updater endpoint must be a plain URL",
);
const channel = `${endpoint.protocol}//${endpoint.host}`;

const pubkeyB64 = cargoToml.match(/^updater_pubkey\s*=\s*"([^"]+)"/m)?.[1];
assert.ok(pubkeyB64, "apps/desktop/Cargo.toml must declare updater_pubkey");
const publicKey = Buffer.from(pubkeyB64, "base64").toString("utf8");
assert.match(publicKey, /^untrusted comment: .+\n[\w+/=]+\s*$/, "invalid updater public key");

const updaterRust = read("apps/desktop/src/update/mod.rs");
assert.ok(
  updaterRust.includes(`"${channel}/latest.json"`),
  "macOS updater in src/update/mod.rs must match the configured release channel",
);
assert.ok(
  updaterRust.includes(`"${channel}/portable-latest.json"`),
  "Windows updater in src/update/mod.rs must use the same release channel",
);
assert.ok(
  updaterRust.includes(`"${pubkeyB64}"`),
  "embedded updater public key in src/update/mod.rs must match Cargo.toml",
);

const bundleResourcesMatch = cargoToml.match(/^bundle_resources\s*=\s*(\[[^\]]*\])/m)?.[1];
assert.ok(bundleResourcesMatch, "apps/desktop/Cargo.toml must declare bundle_resources");
const bundleResources = JSON.parse(bundleResourcesMatch);
for (const name of ["LICENSE", "THIRD-PARTY-LICENSES.md"]) {
  assert.ok(bundleResources.includes(name), `${name} must be listed in bundle_resources`);
  assert.ok(read(name).includes("MIT License"), `${name} must retain the MIT license`);
}
for (const name of ["agent_v1.proto", "aiserver_v1.proto"]) {
  assert.ok(read(`protocols/cursor/${name}`).length > 0, `${name} is required`);
}

const args = process.argv.slice(2);
if (args.length) {
  assert.equal(args.length, 2, "usage: check-release.mjs [--tag vMAJOR.MINOR.PATCH]");
  assert.equal(args[0], "--tag");
  assert.equal(args[1], `v${version}`, "release tag must match the desktop version");
}
console.log(`Release configuration verified: ${channel} v${version} (${fileURLToPath(root)})`);
