import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const script = new vm.Script(readFileSync(new URL("../../site/main.js", import.meta.url), "utf8"));
const base = "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/3.0.9/cursor-byok-3.0.9";
const artifact = (suffix) => ({ url: base + suffix, sha256: "a".repeat(64), size: 42 });
const manifest = {
  id: "dev.cursorbyok.desktop",
  version: "3.0.9",
  platforms: {
    "macos-aarch64": artifact("-macos-aarch64.app.tar.gz"),
    "macos-x86_64": artifact("-macos-x86_64.app.tar.gz"),
    "windows-x86_64": artifact("-windows-amd64.zip"),
  },
};

async function updates(body, fetch = async () => ({ ok: true, json: async () => body })) {
  const changed = {};
  const document = {
    querySelectorAll: () => [],
    querySelector(selector) {
      if (selector === "[data-release-version]") return changed;
      const key = selector.match(/^\[data-release="(.+)"\]$/)?.[1];
      return key ? { setAttribute: (attr, value) => { changed[key + "." + attr] = value; } } : null;
    },
  };
  const window = { matchMedia: () => ({ matches: true }) };
  script.runInNewContext({ document, window, navigator: {}, fetch });
  await new Promise(setImmediate);
  return changed;
}

test("full and partial releases only update the available installers on the fixed channel", async () => {
  const win = { textContent: "当前版本 3.0.9。", "windows.href": base + "-windows-x64-setup.exe" };
  assert.deepEqual(await updates(manifest), {
    ...win,
    "macos.href": base + "-macos-arm64.dmg",
    "macos-x64.href": base + "-macos-x64.dmg",
  });
  const platforms = { "windows-x86_64": manifest.platforms["windows-x86_64"] };
  assert.deepEqual(await updates({ ...manifest, platforms }), win);
});

test("a failed request or inconsistent manifest leaves the page untouched", async () => {
  for (const change of [
    { id: "another" }, { version: ["3.0.9"] }, { version: "3.1.0-rc.1" },
    { platforms: [] }, { platforms: { linux: {} } },
  ]) assert.deepEqual(await updates({ ...manifest, ...change }), {});
  for (const change of [{ url: "https://elsewhere.invalid/" }, { size: 0 }, { sha256: "bad" }]) {
    const win = { ...manifest.platforms["windows-x86_64"], ...change };
    assert.deepEqual(await updates({ ...manifest, platforms: { ...manifest.platforms, "windows-x86_64": win } }), {});
  }
  assert.deepEqual(await updates(null, async () => ({ ok: false })), {});
  assert.deepEqual(await updates(null, async () => { throw new Error("offline"); }), {});
});
