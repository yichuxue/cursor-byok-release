import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const scriptSource = readFileSync(new URL("../../site/main.js", import.meta.url), "utf8");

function highlightedOs(navigator) {
  const attributes = new Map();
  const platforms = { setAttribute: (key, value) => attributes.set(key, value) };
  const document = {
    querySelector: (selector) => (selector === ".platforms" ? platforms : null),
    querySelectorAll: () => [],
  };
  const window = { matchMedia: () => ({ matches: true }) };
  const fetch = async () => ({ ok: false });
  vm.runInNewContext(scriptSource, { window, document, navigator, fetch }, { filename: "site/main.js" });
  return attributes.get("data-os");
}

test("highlights desktop macOS and Windows including touch Windows", () => {
  for (const nav of [
    { userAgentData: { platform: "macOS", mobile: false }, platform: "MacIntel", maxTouchPoints: 0 },
    { platform: "MacIntel", maxTouchPoints: 0 }, { platform: "MacIntel" },
    { platform: "MacPPC" }, { platform: "Mac68K" }, { platform: "Macintosh" }, { platform: "MacARM64" },
    { userAgentData: { platform: "", mobile: false }, platform: "MacIntel", maxTouchPoints: 0 },
  ]) assert.equal(highlightedOs(nav), "macos", JSON.stringify(nav));
  for (const nav of [
    { userAgentData: { platform: "Windows", mobile: false }, platform: "Win32", maxTouchPoints: 10 },
    { platform: "Win32", maxTouchPoints: 0 }, { platform: "Win32", maxTouchPoints: 10 },
    { platform: "Win64", maxTouchPoints: 0 }, { platform: "Windows" },
  ]) assert.equal(highlightedOs(nav), "windows", JSON.stringify(nav));
});

test("skips iPhone/iPad, touch MacIntel, Darwin, mobile, and other OSes", () => {
  for (const nav of [
    { platform: "iPhone", maxTouchPoints: 5 }, { platform: "iPad", maxTouchPoints: 5 }, { platform: "iPod", maxTouchPoints: 5 },
    { platform: "MacIntel", maxTouchPoints: 5 }, { platform: "MacIntel", maxTouchPoints: 1 },
    { userAgentData: { platform: "iOS", mobile: true }, platform: "iPhone", maxTouchPoints: 5 },
    { userAgentData: { platform: "iOS", mobile: false }, platform: "MacIntel", maxTouchPoints: 5 },
    { userAgentData: { platform: "macOS", mobile: true }, platform: "MacIntel", maxTouchPoints: 0 },
    { userAgentData: { platform: "Windows", mobile: true }, platform: "Win32", maxTouchPoints: 5 },
    { platform: "Darwin" }, { userAgentData: { platform: "Darwin", mobile: false }, platform: "Darwin" },
    { userAgentData: { platform: "Linux", mobile: false }, platform: "MacIntel", maxTouchPoints: 0 },
    { platform: "Linux x86_64" }, { userAgentData: { platform: "Android", mobile: true } }, { userAgentData: { platform: "Chrome OS", mobile: false } },
    { platform: "Windows Phone" }, { platform: "WinCE" }, { platform: "FreeBSD amd64" }, { platform: "" },
  ]) assert.equal(highlightedOs(nav), undefined, JSON.stringify(nav));
});
