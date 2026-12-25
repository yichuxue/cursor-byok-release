import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { checkDesktopCrateManifest, checkDesktopIdentity } from "./desktop-identity.mjs";
import { checkWorkflowLipoVerifyArch } from "./workflow-lipo.mjs";

const root = new URL("../../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root), "utf8");
const readBytes = (path) => readFileSync(new URL(path, root));

const nsh = JSON.parse(read("apps/desktop/nsh.json"));
checkDesktopIdentity(nsh);
const { version } = nsh;

const desktopToml = read("apps/desktop/Cargo.toml");
const { nshVersion } = checkDesktopCrateManifest(desktopToml, version);

assert.equal(
  read("Cargo.lock").match(/name = "nsh-app-cursor-byok"\r?\nversion = "([^"]+)"/)?.[1],
  version,
  `Cargo.lock nsh-app-cursor-byok package version must match ${version}`,
);

assert.ok(readBytes(`apps/desktop/${nsh.icon}`).length > 0, `apps/desktop/${nsh.icon} must exist and be non-empty`);

const notes = read(`.github/release-notes/${version}.md`);
assert.equal(
  notes.split(/\r?\n/, 1)[0],
  `# Cursor BYOK v${version}`,
  "release notes must exist and match the desktop version",
);
for (const marker of ["<!-- lang:zh-CN -->", "<!-- /lang:zh-CN -->", "<!-- lang:en-US -->", "<!-- /lang:en-US -->"]) {
  assert.ok(notes.includes(marker), `.github/release-notes/${version}.md must include ${marker}`);
}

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
const minisignBytes = Buffer.from(publicKey.trim().split(/\r?\n/)[1].trim(), "base64");
assert.equal(minisignBytes.length, 42, "updater_pubkey must decode to 42-byte Ed25519 minisign payload");
assert.equal(minisignBytes.subarray(0, 2).toString("ascii"), "Ed", "updater_pubkey must use Ed25519");
const expectedNshPublicKey = minisignBytes.subarray(10, 42).toString("base64");

assert.ok(nsh.updater && typeof nsh.updater === "object", "apps/desktop/nsh.json must declare updater");
assert.equal(nsh.updater.url, endpoints[0], "apps/desktop/nsh.json updater.url must match support/release/channel.json");
assert.equal(nsh.updater.publicKey, expectedNshPublicKey, "apps/desktop/nsh.json updater.publicKey must match channel updater_pubkey");
assert.ok(
  Array.isArray(nsh.capabilities?.openUrl?.schemes) && nsh.capabilities.openUrl.schemes.includes("https"),
  "apps/desktop/nsh.json capabilities.openUrl.schemes must allow https",
);

const bundleResources = releaseChannel.bundle_resources;
assert.ok(Array.isArray(bundleResources), "support/release/channel.json must declare bundle_resources");
for (const name of ["LICENSE", "THIRD-PARTY-LICENSES.md"]) {
  assert.ok(bundleResources.includes(name), `${name} must be listed in bundle_resources`);
  assert.ok(read(name).includes("MIT License"), `${name} must retain the MIT license`);
}
for (const name of ["agent_v1.proto", "aiserver_v1.proto", "run_inference.proto"]) {
  assert.ok(read(`protocols/cursor/${name}`).length > 0, `${name} is required`);
}
for (const workflow of ["ci.yml", "release.yml"]) {
  const yaml = read(`.github/workflows/${workflow}`);
  assert.equal(
    yaml.match(/^  NSH_VERSION: "([^"]+)"/m)?.[1],
    nshVersion,
    `.github/workflows/${workflow} must pin NSH_VERSION to ${nshVersion}`,
  );
  if (workflow === "ci.yml") {
    assert.match(
      yaml,
      /^on:\r?\n(?:[ \t].*\r?\n)*?  push:\r?\n    branches:\r?\n      - main$/m,
      ".github/workflows/ci.yml must trigger on push to main (expected repo convention under on.push.branches; update check-release.mjs if intentionally changed)",
    );
  }
  if (workflow === "release.yml") {
    checkWorkflowLipoVerifyArch(yaml, ".github/workflows/release.yml");
    const jobBlock = (job) =>
      yaml.match(new RegExp(`^  ${job}:\\r?\\n(?: {4,}[^\\r\\n]*(?:\\r?\\n|$)|\\r?\\n)*`, "m"))?.[0] ?? "";
    const buildMacosBlock = jobBlock("build-macos");
    const publishGithubBlock = jobBlock("publish-github");
    assert.match(
      buildMacosBlock,
      /^    needs:\s*\[[^\]]*\bchecks\b[^\]]*\]$/m,
      ".github/workflows/release.yml build-macos job must depend on checks (update check-release.mjs if intentionally changed)",
    );
    assert.match(
      buildMacosBlock,
      /^    strategy:\r?\n(?:      [^\r\n]*\r?\n)*?      max-parallel:\s*1$/m,
      ".github/workflows/release.yml build-macos job must set strategy.max-parallel: 1 (update check-release.mjs if intentionally changed)",
    );
    assert.ok(
      /^[ \t]+channel=.*trailers:key=Release-Channel,valueonly/m.test(yaml) &&
        /^[ \t]+if \[\[ "\$channel" == oss \]\]; then\r?\n[ \t]+should_publish_github=false$/m.test(yaml) &&
        /^[ \t]+needs\.prepare\.outputs\.should_publish_github == 'true'$/m.test(publishGithubBlock),
      ".github/workflows/release.yml must preserve Release-Channel: oss skipping publish-github (update check-release.mjs if intentionally changed)",
    );
  }
}

const args = process.argv.slice(2);
if (args.length) {
  assert.equal(args.length, 2, "usage: check-release.mjs [--tag vMAJOR.MINOR.PATCH]");
  assert.equal(args[0], "--tag");
  assert.equal(args[1], `v${version}`, "release tag must match the desktop version");
}
console.log(`Release configuration verified: ${channel} v${version} (${fileURLToPath(root)})`);
