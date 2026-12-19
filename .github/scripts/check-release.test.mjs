import assert from "node:assert/strict";
import test from "node:test";
import { checkDesktopIdentity, checkServerAndNativeManifests } from "./desktop-identity.mjs";

const desktop = {
  name: "Cursor BYOK",
  id: "dev.cursorbyok.desktop",
  version: "2.0.3",
  build: 1,
  singleInstance: true,
  dependencies: {
    "cursor-byok-native": { path: "ext/cursor-byok-native" },
  },
};

const serverToml = [
  "[package]",
  'name = "cursor-server"',
  'version = "0.1.0"',
  "",
  "[lib]",
  'name = "cursor_server"',
].join("\n");

const nativeToml = [
  "[package]",
  'name = "cursor-byok-native"',
  'version = "0.1.0"',
  "",
  "[dependencies]",
  'cursor-server = { path = "../../../../server" }',
  'nsh-core = "=0.9.0"',
].join("\n");

test("desktop installation identity and version are read from nsh.json", () => {
  checkDesktopIdentity(desktop);
  checkDesktopIdentity({ ...desktop, build: Number.MAX_SAFE_INTEGER });
  for (const invalid of [null, undefined, [], "nsh.json"]) {
    assert.throws(() => checkDesktopIdentity(invalid), /nsh\.json/);
  }
  for (const version of [undefined, null, "", "2.0", "v2.0.3", "2.0.3-rc.1", 203]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, version }), /SemVer/);
  }
});

test("neither a mismatch nor a rename can change the installation contract", () => {
  for (const [field, replacement] of [["name", "Cursor BYOK Preview"], ["id", "dev.cursorbyok.preview"]]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, [field]: replacement }), /nsh\.json/);
    assert.throws(() => checkDesktopIdentity({ ...desktop, [field]: undefined }), /nsh\.json/);
  }
  for (const dependencies of [undefined, {}, { "cursor-byok-native": { path: "../other" } }]) {
    assert.throws(() => checkDesktopIdentity({ ...desktop, dependencies }), /cursor-byok-native/);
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

test("server library and NSH native extension manifests stay linked and pinned", () => {
  checkServerAndNativeManifests(serverToml, nativeToml);
  assert.throws(() => checkServerAndNativeManifests(serverToml.replace('"cursor_server"', '"other"'), nativeToml), /cursor_server/);
  assert.throws(() => checkServerAndNativeManifests(`${serverToml}\n[package]\nname = "cursor-server"`, nativeToml), /only once/);
  assert.throws(() => checkServerAndNativeManifests(serverToml, nativeToml.replace("=0.9.0", "0.9.0")), /nsh-core/);
  assert.throws(() => checkServerAndNativeManifests(serverToml, nativeToml.replace("../../../../server", "../server")), /server/);
});
