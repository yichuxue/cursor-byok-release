import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { checkDesktopIdentity, checkServerAndNativeManifests } from "./desktop-identity.mjs";

const root = new URL("../../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root), "utf8");

const nsh = JSON.parse(read("apps/desktop/nsh.json"));
checkDesktopIdentity(nsh);
const { version } = nsh;

const serverToml = read("server/Cargo.toml");
const nativeToml = read("apps/desktop/ext/cursor-byok-native/Cargo.toml");
checkServerAndNativeManifests(serverToml, nativeToml);

assert.equal(
  read(`.github/release-notes/${version}.md`).split(/\r?\n/, 1)[0],
  `# Cursor BYOK v${version}`,
  "release notes must exist and match the desktop version",
);

const serverVersion = serverToml.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
assert.equal(
  read("Cargo.lock").match(/name = "cursor-server"\r?\nversion = "([^"]+)"/)?.[1],
  serverVersion,
  `Cargo.lock cursor-server package version must match ${serverVersion}`,
);

const releaseChannel = JSON.parse(read("support/release/channel.json"));
const endpoints = releaseChannel.updater_endpoints;
assert.ok(Array.isArray(endpoints) && endpoints.length === 1, "exactly one updater endpoint is required");

const endpoint = new URL(endpoints[0]);
assert.equal(endpoint.protocol, "https:", "updater endpoint must use HTTPS");
assert.equal(endpoint.pathname, "/latest.json", "updater endpoint must point at /latest.json");
assert.equal(
  endpoint.username + endpoint.password + endpoint.search + endpoint.hash,
  "",
  "updater endpoint must be a plain URL",
);
const channel = `${endpoint.protocol}//${endpoint.host}`;

const pubkeyB64 = releaseChannel.updater_pubkey;
assert.ok(typeof pubkeyB64 === "string" && pubkeyB64.length > 0, "support/release/channel.json must declare updater_pubkey");
const publicKey = Buffer.from(pubkeyB64, "base64").toString("utf8");
assert.match(publicKey, /^untrusted comment: .+\n[\w+/=]+\s*$/, "invalid updater public key");

const bundleResources = releaseChannel.bundle_resources;
assert.ok(Array.isArray(bundleResources), "support/release/channel.json must declare bundle_resources");
for (const name of ["LICENSE", "THIRD-PARTY-LICENSES.md"]) {
  assert.ok(bundleResources.includes(name), `${name} must be listed in bundle_resources`);
  assert.ok(read(name).includes("MIT License"), `${name} must retain the MIT license`);
}
for (const name of ["agent_v1.proto", "aiserver_v1.proto", "run_inference.proto"]) {
  assert.ok(read(`protocols/cursor/${name}`).length > 0, `${name} is required`);
}

const args = process.argv.slice(2);
if (args.length) {
  assert.equal(args.length, 2, "usage: check-release.mjs [--tag vMAJOR.MINOR.PATCH]");
  assert.equal(args[0], "--tag");
  assert.equal(args[1], `v${version}`, "release tag must match the desktop version");
}
console.log(`Release configuration verified: ${channel} v${version} (${fileURLToPath(root)})`);
