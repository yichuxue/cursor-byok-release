import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { checkDesktopCrateManifest, checkDesktopIdentity } from "./desktop-identity.mjs";
import { checkWorkflowLipoVerifyArch } from "./workflow-lipo.mjs";

const root = new URL("../../", import.meta.url);
const rootPath = fileURLToPath(root);
const checkReleasePath = fileURLToPath(new URL("./check-release.mjs", import.meta.url));

const desktop = {
  name: "Cursor BYOK",
  id: "dev.cursorbyok.desktop",
  version: "3.0.0",
  build: 1,
  icon: "assets/icon.png",
  singleInstance: true,
  rust: ".",
};

const desktopToml = [
  "[package]",
  'name = "nsh-app-cursor-byok"',
  'version = "3.0.0"',
  'edition = "2024"',
  "",
  "[dependencies]",
  'nsh-core = "=0.9.0"',
  'nsh-base = "=0.9.0"',
].join("\n");

test("desktop installation identity and version are read from nsh.json", () => {
  checkDesktopIdentity(desktop);
  checkDesktopIdentity({ ...desktop, build: Number.MAX_SAFE_INTEGER });
  for (const invalid of [null, undefined, [], "nsh.json"]) {
    assert.throws(() => checkDesktopIdentity(invalid), /nsh\.json/);
  }
  for (const version of [undefined, null, "", "3.0", "v3.0.0", "3.0.0-rc.1", 300]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, version }), /SemVer/);
  }
});

test("neither a mismatch nor a rename can change the installation contract", () => {
  for (const [field, replacement] of [["name", "Cursor BYOK Preview"], ["id", "dev.cursorbyok.preview"]]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, [field]: replacement }), /nsh\.json/);
    assert.throws(() => checkDesktopIdentity({ ...desktop, [field]: undefined }), /nsh\.json/);
  }
  for (const rust of [undefined, "", "ext/cursor-byok-native", "./src"]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, rust }), /rust/);
  }
  for (const icon of [undefined, "", 123]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, icon }), /icon/);
  }
});

test("NSH requires a positive safe integer build without coercion", () => {
  for (const build of [undefined, null, false, true, "1", 0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, build }), /build must be a positive safe integer/);
  }
});

test("NSH must explicitly enable single-instance operation", () => {
  for (const singleInstance of [undefined, null, false, "true", 1]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, singleInstance }), /singleInstance must be true/);
  }
});

test("desktop crate manifest stays named, version-synced, and pinned to NSH", () => {
  assert.deepEqual(checkDesktopCrateManifest(desktopToml, "3.0.0"), {
    version: "3.0.0",
    nshVersion: "0.9.0",
  });
  assert.throws(() => checkDesktopCrateManifest(desktopToml, "3.0.1"), /must match apps\/desktop\/nsh\.json/);
  assert.throws(
    () => checkDesktopCrateManifest(desktopToml.replace('"nsh-app-cursor-byok"', '"other"'), "3.0.0"),
    /nsh-app-cursor-byok/,
  );
  assert.throws(
    () => checkDesktopCrateManifest(`${desktopToml}\n[package]\nname = "nsh-app-cursor-byok"`, "3.0.0"),
    /only once/,
  );
  assert.throws(
    () => checkDesktopCrateManifest(desktopToml.replace('nsh-core = "=0.9.0"', 'nsh-core = "0.9.0"'), "3.0.0"),
    /nsh-core/,
  );
  assert.throws(
    () => checkDesktopCrateManifest(desktopToml.replace('nsh-base = "=0.9.0"', 'nsh-base = "=0.8.0"'), "3.0.0"),
    /nsh-base/,
  );
});

test("release.yml lipo -verify_arch passes and ignores comment lines", () => {
  const releaseWorkflow = readFileSync(new URL(".github/workflows/release.yml", root), "utf8");
  assert.equal(checkWorkflowLipoVerifyArch(releaseWorkflow), 1);
  assert.equal(
    checkWorkflowLipoVerifyArch(`# lipo -verify_arch "$arch" "$app/Contents/MacOS/$binary"\n${releaseWorkflow}`),
    1,
  );
});

test("v3.0.5 reversed lipo -verify_arch order fails", () => {
  const releaseWorkflow = readFileSync(new URL(".github/workflows/release.yml", root), "utf8");
  const v305Broken = releaseWorkflow.replace(
    'lipo "$app/Contents/MacOS/$binary" -verify_arch "$arch"',
    'lipo -verify_arch "$arch" "$app/Contents/MacOS/$binary"',
  );
  assert.notEqual(v305Broken, releaseWorkflow);
  assert.throws(() => checkWorkflowLipoVerifyArch(v305Broken), /invalid lipo -verify_arch command/);
});

test("swapped operands and missing binary or architecture arguments fail", () => {
  assert.throws(
    () => checkWorkflowLipoVerifyArch('lipo "$arch" -verify_arch "$app/Contents/MacOS/$binary"'),
    /invalid binary path/,
  );
  assert.throws(
    () => checkWorkflowLipoVerifyArch('lipo "$app/Contents/MacOS/$binary" -verify_arch'),
    /invalid lipo -verify_arch command/,
  );
  assert.throws(
    () => checkWorkflowLipoVerifyArch('lipo -verify_arch "$arch"'),
    /invalid lipo -verify_arch command/,
  );
  assert.throws(
    () => checkWorkflowLipoVerifyArch('lipo "$app/Contents/MacOS/$binary" -verify_arch aarch64'),
    /invalid architecture/,
  );
});

test("release workflow missing a lipo -verify_arch invocation fails", () => {
  assert.throws(
    () => checkWorkflowLipoVerifyArch('# lipo "$app/Contents/MacOS/$binary" -verify_arch "$arch"\necho ok\n'),
    /missing macOS lipo -verify_arch check/,
  );
});

test("supported lipo -verify_arch binary path formats pass", () => {
  const validLines = [
    'lipo "$app/Contents/MacOS/$binary" -verify_arch "$arch"',
    'lipo "${app}/Contents/MacOS/${binary}" -verify_arch "${arch}"',
    'lipo "target/aarch64-apple-darwin/release/bundle/macos/Cursor BYOK.app/Contents/MacOS/Cursor BYOK" -verify_arch arm64',
    'lipo "target/$TARGET/release/bundle/macos/Cursor BYOK.app/Contents/MacOS/$binary" -verify_arch "$arch"',
    "lipo 'target/release/bundle/macos/Cursor BYOK.app/Contents/MacOS/Cursor BYOK' -verify_arch 'x86_64'",
    "lipo target/aarch64-apple-darwin/release/cursor-byok -verify_arch arm64e",
    "lipo $app/Contents/MacOS/$binary -verify_arch $arch",
  ];
  for (const line of validLines) {
    assert.equal(checkWorkflowLipoVerifyArch(line), 1, `expected valid line to pass: ${line}`);
  }
});

test("unclosed quotes, blank paths, and unsupported lipo binary formats fail", () => {
  const invalidCases = [
    ['lipo "$app/Contents/MacOS/$binary -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ['lipo $app/Contents/MacOS/$binary" -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ["lipo 'target/release/cursor-byok -verify_arch arm64", /invalid lipo -verify_arch command/],
    ["lipo target/release/cursor-byok' -verify_arch arm64", /invalid lipo -verify_arch command/],
    ['lipo "$app/Contents/MacOS/$binary\' -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ['lipo "$app/Contents/MacOS/$binary\\" -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ['lipo "$app"/Contents/MacOS/"$binary" -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ['lipo "$app/Contents/MacOS/$binary" -verify_arch "$arch', /invalid lipo -verify_arch command/],
    ["lipo \"$app/Contents/MacOS/$binary\" -verify_arch arm64'", /invalid lipo -verify_arch command/],
    ["lipo target/Cursor BYOK.app/Contents/MacOS/cursor-byok -verify_arch arm64", /invalid lipo -verify_arch command/],
    ['lipo "" -verify_arch "$arch"', /invalid binary path/],
    ["lipo '' -verify_arch \"$arch\"", /invalid binary path/],
    ['lipo "   " -verify_arch "$arch"', /invalid binary path/],
    ["lipo '   ' -verify_arch arm64", /invalid binary path/],
    ['lipo "\t" -verify_arch "$arch"', /invalid binary path/],
    ['lipo " $app/Contents/MacOS/$binary" -verify_arch "$arch"', /invalid binary path/],
    ['lipo "$app/Contents/MacOS/$binary " -verify_arch "$arch"', /invalid binary path/],
    ['lipo " arm64 " -verify_arch "$arch"', /invalid binary path/],
    ['lipo " -verify_arch" -verify_arch "$arch"', /invalid binary path/],
    ["lipo '$app/Contents/MacOS/$binary' -verify_arch \"$arch\"", /invalid binary path/],
    ['lipo "$app/Contents/MacOS/$binary" -verify_arch \'$arch\'', /invalid architecture/],
    ['lipo "$(echo app)" -verify_arch arm64', /invalid binary path/],
    ['lipo "$app/Contents/MacOS/$binary;" -verify_arch "$arch"', /invalid binary path/],
  ];
  for (const [line, expectedError] of invalidCases) {
    assert.throws(() => checkWorkflowLipoVerifyArch(line), expectedError, `expected invalid line to fail: ${line}`);
  }
});

test("check-release CLI executes unconditionally directly and via symlink", () => {
  const direct = spawnSync(process.execPath, [checkReleasePath, "--tag", "v0.0.0"], { encoding: "utf8" });
  assert.notEqual(direct.status, 0);
  assert.match(direct.stderr, /release tag must match the desktop version/);

  const tempDir = mkdtempSync(join(tmpdir(), "cursor-byok-check-release-"));
  try {
    const repoLink = join(tempDir, "repo-link");
    symlinkSync(rootPath, repoLink, process.platform === "win32" ? "junction" : "dir");
    const viaLink = spawnSync(
      process.execPath,
      [join(repoLink, ".github/scripts/check-release.mjs"), "--tag", "v0.0.0"],
      { encoding: "utf8" },
    );
    assert.notEqual(viaLink.status, 0);
    assert.match(viaLink.stderr, /release tag must match the desktop version/);
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
});

function runCheckReleaseWithWorkflow(workflowName, content) {
  const tempDir = mkdtempSync(join(tmpdir(), "cursor-byok-workflow-guard-"));
  const dirLinkType = process.platform === "win32" ? "junction" : "dir";
  try {
    for (const dir of ["apps", "protocols", "support"]) {
      symlinkSync(join(rootPath, dir), join(tempDir, dir), dirLinkType);
    }
    for (const file of ["Cargo.lock", "LICENSE", "THIRD-PARTY-LICENSES.md"]) {
      copyFileSync(join(rootPath, file), join(tempDir, file));
    }
    mkdirSync(join(tempDir, ".github/scripts"), { recursive: true });
    mkdirSync(join(tempDir, ".github/workflows"), { recursive: true });
    symlinkSync(join(rootPath, ".github/release-notes"), join(tempDir, ".github/release-notes"), dirLinkType);
    for (const script of ["check-release.mjs", "desktop-identity.mjs", "workflow-lipo.mjs"]) {
      copyFileSync(join(rootPath, ".github/scripts", script), join(tempDir, ".github/scripts", script));
    }
    for (const wf of ["ci.yml", "release.yml"]) {
      const text = wf === workflowName ? content : readFileSync(join(rootPath, ".github/workflows", wf), "utf8");
      writeFileSync(join(tempDir, ".github/workflows", wf), text);
    }
    return spawnSync(process.execPath, [join(tempDir, ".github/scripts/check-release.mjs")], {
      encoding: "utf8",
    });
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
}

test("workflow regression guards verify ci main push trigger, macOS serialization, and oss channel skip", () => {
  const ok = spawnSync(process.execPath, [checkReleasePath], { encoding: "utf8" });
  assert.equal(ok.status, 0, ok.stderr);

  const ciYaml = readFileSync(new URL(".github/workflows/ci.yml", root), "utf8");
  const releaseYaml = readFileSync(new URL(".github/workflows/release.yml", root), "utf8");

  const cases = [
    ["ci.yml", ciYaml.replace("  push:\n    branches:\n      - main\n", ""), /trigger on push to main/],
    ["release.yml", releaseYaml.replace("needs: [prepare, checks]", "needs: [prepare]"), /build-macos job must depend on checks/],
    ["release.yml", releaseYaml.replace("      max-parallel: 1\n", ""), /strategy\.max-parallel: 1/],
    ["release.yml", releaseYaml.replaceAll("should_publish_github=false", "should_publish_github=true"), /Release-Channel: oss/],
    [
      "release.yml",
      releaseYaml.replace(
        "needs.prepare.outputs.should_publish_github == 'true'",
        "# needs.prepare.outputs.should_publish_github == 'true'",
      ),
      /Release-Channel: oss/,
    ],
  ];
  for (const [workflowName, mutated, expectedError] of cases) {
    const res = runCheckReleaseWithWorkflow(workflowName, mutated);
    assert.notEqual(res.status, 0, `${workflowName} mutation should fail`);
    assert.match(res.stderr, expectedError);
  }
});

test("check-release lipo guard rejects unclosed quotes and blank paths in release.yml while allowing quoted spaces", () => {
  const releaseYaml = readFileSync(new URL(".github/workflows/release.yml", root), "utf8");
  const originalLipoLine = 'lipo "$app/Contents/MacOS/$binary" -verify_arch "$arch"';
  assert.ok(releaseYaml.includes(originalLipoLine));

  const spacedPath = runCheckReleaseWithWorkflow(
    "release.yml",
    releaseYaml.replace(
      originalLipoLine,
      'lipo "target/$TARGET/release/bundle/macos/Cursor BYOK.app/Contents/MacOS/$binary" -verify_arch "$arch"',
    ),
  );
  assert.equal(spacedPath.status, 0, spacedPath.stderr);

  const invalidMutations = [
    ['lipo "$app/Contents/MacOS/$binary -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ['lipo $app/Contents/MacOS/$binary" -verify_arch "$arch"', /invalid lipo -verify_arch command/],
    ['lipo "   " -verify_arch "$arch"', /invalid binary path/],
  ];
  for (const [replacement, expectedError] of invalidMutations) {
    const res = runCheckReleaseWithWorkflow("release.yml", releaseYaml.replace(originalLipoLine, replacement));
    assert.notEqual(res.status, 0, `mutated lipo line should fail check-release: ${replacement}`);
    assert.match(res.stderr, expectedError);
  }
});
