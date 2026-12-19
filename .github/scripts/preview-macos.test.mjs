import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { checkMetadata, checkSource } from "../../support/release/preview-macos.mjs";

const source = JSON.parse(readFileSync(new URL("../../apps/desktop/nsh.json", import.meta.url), "utf8"));
const resource = { id: "dev.cursorbyok.desktop.preview", name: "Cursor BYOK Preview", version: source.version };
const plist = {
  CFBundleIdentifier: resource.id,
  CFBundleName: resource.name,
  CFBundleDisplayName: resource.name,
  CFBundleExecutable: "CursorBYOKPreview",
  CFBundleShortVersionString: source.version,
  CFBundleVersion: String(source.build),
};

test("preview overrides leave the installed single-instance manifest intact", () => {
  checkMetadata(source, plist, resource);
  for (const override of [{ id: resource.id }, { singleInstance: false }, { build: 0 }, { version: "" }]) {
    assert.throws(() => checkSource({ ...source, ...override }));
  }
});

test("preview rejects a mismatched bundle, runner, or executable", () => {
  for (const override of [
    { CFBundleIdentifier: source.id }, { CFBundleVersion: "0" }, { CFBundleExecutable: "../CursorBYOK" },
    { CFBundleShortVersionString: "unknown" }, { CFBundleDisplayName: source.name },
  ]) {
    assert.throws(() => checkMetadata(source, { ...plist, ...override }, resource));
  }
  for (const override of [{ id: source.id }, { name: source.name }, { version: "unknown" }]) {
    assert.throws(() => checkMetadata(source, plist, { ...resource, ...override }));
  }
});

test("preview rejects any directory override in the source or packaged runner", () => {
  for (const override of [{ dataDir: "/tmp" }, { logDir: "/tmp" }]) {
    assert.throws(() => checkSource({ ...source, ...override }));
    assert.throws(() => checkMetadata(source, plist, { ...resource, ...override }));
  }
});
