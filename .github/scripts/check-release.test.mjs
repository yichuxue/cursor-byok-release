import assert from "node:assert/strict";
import test from "node:test";
import { checkDesktopCrateManifest, checkDesktopIdentity } from "./desktop-identity.mjs";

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
