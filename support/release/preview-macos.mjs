import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkDesktopIdentity } from "../../.github/scripts/desktop-identity.mjs";

const root = resolve(import.meta.dirname, "../..");
const desktop = join(root, "apps/desktop");
const name = "Cursor BYOK Preview";
export const previewID = "dev.cursorbyok.desktop.preview";

function checkDirectories(config) {
  for (const key of ["dataDir", "logDir"]) assert.ok(!Object.hasOwn(config, key), `Unexpected ${key}`);
}

export function checkSource(source) {
  checkDesktopIdentity(source);
  checkDirectories(source);
}

export function checkMetadata(source, plist, resource) {
  checkSource(source);
  assert.equal(plist.CFBundleIdentifier, previewID);
  assert.equal(plist.CFBundleName, name);
  assert.equal(plist.CFBundleDisplayName, name);
  assert.equal(plist.CFBundleShortVersionString, source.version);
  assert.equal(plist.CFBundleVersion, String(source.build));
  assert.equal(plist.CFBundleExecutable, "CursorBYOKPreview");
  assert.equal(resource.id, previewID);
  assert.equal(resource.name, name);
  assert.equal(resource.version, source.version);
  checkDirectories(resource);
}

function readJSON(path) {
  return JSON.parse(readFileSync(path, "utf8"));
}

export function verifyPreview(bundle) {
  assert.equal(process.platform, "darwin");
  const contents = join(bundle, "Contents");
  const plist = JSON.parse(execFileSync("/usr/bin/plutil", [
    "-convert", "json", "-o", "-", join(contents, "Info.plist"),
  ], { encoding: "utf8" }));
  checkMetadata(readJSON(join(desktop, "nsh.json")), plist, readJSON(join(contents, "Resources/nsh/app.json")));
  const executable = join(contents, "MacOS", plist.CFBundleExecutable);
  assert.equal(execFileSync("/usr/bin/lipo", ["-archs", executable], { encoding: "utf8" }).trim(), "arm64");
  execFileSync("/usr/bin/codesign", ["--verify", "--deep", "--strict", bundle]);
  const signature = spawnSync("/usr/bin/codesign", ["--display", "--verbose=4", bundle], { encoding: "utf8" });
  assert.equal(signature.status, 0);
  const fields = signature.stderr.split("\n");
  assert.ok(fields.includes(`Identifier=${previewID}`));
  assert.ok(fields.includes("Signature=adhoc"));
  return executable;
}

function archivePreview(output, bundle) {
  const guide = "README.txt";
  copyFileSync(join(import.meta.dirname, "preview-macos.txt"), join(output, guide));
  const supplier = "supplier.mjs";
  copyFileSync(join(root, "support/appkit", supplier), join(output, supplier));
  const archive = "Cursor-BYOK-Preview-macos-arm64.zip";
  execFileSync("/usr/bin/zip", ["-qry", archive, basename(bundle), guide, supplier], {
    cwd: output, env: { PATH: "/usr/bin:/bin" },
  });
  const bytes = readFileSync(join(output, archive));
  const digest = createHash("sha256").update(bytes).digest("hex");
  writeFileSync(join(output, "SHA256SUMS"), `${digest}  ${archive}\n`, { flag: "wx" });
  console.log(`SHA-256 ${digest}  ${join(output, archive)}`);
  return { archive, guide };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  assert.equal(process.platform, "darwin");
  assert.equal(process.arch, "arm64");
  assert.ok(process.argv.length === 2 || (process.argv.length === 3 && process.argv[2] === "--check"));
  checkSource(readJSON(join(desktop, "nsh.json")));
  const { HOME, PATH, TMPDIR } = process.env;
  const options = {
    cwd: desktop, stdio: "inherit",
    env: {
      HOME, PATH, TMPDIR, CARGO_NET_OFFLINE: "true", NO_COLOR: "1",
      CARGO_PROFILE_RUNNER_LTO: "false", CARGO_PROFILE_RUNNER_CODEGEN_UNITS: "128",
      CARGO_PROFILE_RUNNER_OPT_LEVEL: "0",
    },
  };
  execFileSync(process.execPath, [join(root, ".github/scripts/check-nsh.mjs"), "ext/cursor-byok-native/Cargo.toml"], options);
  const target = join(root, "target");
  mkdirSync(target, { recursive: true });
  const output = mkdtempSync(join(target, "byok-preview."));
  execFileSync("nsh", [
    "package", "--target", "macos", "--arch", "arm64", "--name", name, "--id", previewID,
    "--icon", "icons/linux-512x512.png", "--out", output,
  ], options);
  const bundle = join(output, `${name}.app`);
  verifyPreview(bundle);
  console.log(`Verified ${bundle}`);
  const { archive, guide } = archivePreview(output, bundle);
  if (process.argv[2] === "--check") {
    execFileSync(process.execPath, [join(import.meta.dirname, "check-preview-macos.mjs"), bundle,
      archive, guide], options);
  }
}
