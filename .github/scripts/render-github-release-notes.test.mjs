import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  cleanReleaseNotes,
  releaseAssets,
  renderGitHubReleaseNotes,
} from "./render-github-release-notes.mjs";

const SAMPLE_NOTES = [
  "# Cursor BYOK v3.0.0",
  "",
  "<!-- lang:zh-CN -->",
  "## 新增",
  "- 特性 A",
  "<!-- /lang:zh-CN -->",
  "",
  "---",
  "",
  "<!-- lang:en-US -->",
  "## Added",
  "- Feature A",
  "<!-- /lang:en-US -->",
  "",
].join("\n");

test("cleanReleaseNotes strips title heading and language comment markers", () => {
  const cleaned = cleanReleaseNotes(SAMPLE_NOTES, "3.0.0");
  assert.ok(!cleaned.includes("# Cursor BYOK v3.0.0"));
  assert.ok(!cleaned.includes("<!-- lang:"));
  assert.ok(!cleaned.includes("<!-- /lang:"));
  assert.ok(cleaned.includes("## 新增\n- 特性 A"));
  assert.ok(cleaned.includes("## Added\n- Feature A"));
});

test("cleanReleaseNotes rejects mismatched release note headings", () => {
  assert.throws(
    () => cleanReleaseNotes("# Cursor BYOK v2.0.5\n\nbody\n", "3.0.0"),
    /# Cursor BYOK v3\.0\.0/,
  );
});

test("cleanReleaseNotes accepts a single leading UTF-8 BOM with CRLF and preserves body characters", () => {
  const bomCrlfNotes = `\uFEFF${SAMPLE_NOTES.replace(/\n/g, "\r\n")}`;
  const expected = cleanReleaseNotes(SAMPLE_NOTES, "3.0.0");
  const cleaned = cleanReleaseNotes(bomCrlfNotes, "3.0.0");

  assert.equal(cleaned, expected);
  assert.ok(!cleaned.includes("\r"));
  assert.ok(cleaned.includes("## 新增\n- 特性 A"));
  assert.ok(cleaned.includes("## Added\n- Feature A"));
  assert.equal(
    renderGitHubReleaseNotes({
      version: "3.0.0",
      repository: "example/cursor-byok",
      rawNotes: bomCrlfNotes,
    }),
    renderGitHubReleaseNotes({
      version: "3.0.0",
      repository: "example/cursor-byok",
      rawNotes: SAMPLE_NOTES,
    }),
  );

  const bodyWithInteriorBom = [
    "\uFEFF# Cursor BYOK v3.0.0",
    "",
    "<!-- lang:zh-CN -->",
    "## 新增",
    "- 保留正文\uFEFF字符",
    "<!-- /lang:zh-CN -->",
    "",
    "<!-- lang:en-US -->",
    "## Added",
    "- Keep body\uFEFFchar",
    "<!-- /lang:en-US -->",
    "",
  ].join("\r\n");
  assert.equal(
    cleanReleaseNotes(bodyWithInteriorBom, "3.0.0"),
    "## 新增\n- 保留正文\uFEFF字符\n\n## Added\n- Keep body\uFEFFchar",
  );
});

test("cleanReleaseNotes rejects wrong version, extra BOM, or invalid heading after BOM", () => {
  assert.throws(
    () => cleanReleaseNotes("\uFEFF# Cursor BYOK v2.0.5\r\n\r\nbody\r\n", "3.0.0"),
    /# Cursor BYOK v3\.0\.0/,
  );
  assert.throws(
    () => cleanReleaseNotes("\uFEFF\uFEFF# Cursor BYOK v3.0.0\r\n\r\nbody\r\n", "3.0.0"),
    /# Cursor BYOK v3\.0\.0/,
  );
  assert.throws(
    () => cleanReleaseNotes("\uFEFF # Cursor BYOK v3.0.0\r\n\r\nbody\r\n", "3.0.0"),
    /# Cursor BYOK v3\.0\.0/,
  );
  assert.throws(
    () => cleanReleaseNotes("\uFEFF# Cursor BYOK v3.0\r\n\r\nbody\r\n", "3.0"),
    /Invalid release version: 3\.0/,
  );
});

test("renderGitHubReleaseNotes includes all six platform assets, checksums, and commit link", () => {
  const rendered = renderGitHubReleaseNotes({
    version: "3.0.0",
    repository: "example/cursor-byok",
    rawNotes: SAMPLE_NOTES,
  });

  for (const asset of releaseAssets("3.0.0")) {
    assert.ok(
      rendered.includes(`https://github.com/example/cursor-byok/releases/download/v3.0.0/${asset}`),
      `missing download URL for ${asset}`,
    );
  }
  assert.ok(
    rendered.includes("https://github.com/example/cursor-byok/releases/download/v3.0.0/SHA256SUMS.txt"),
  );
  assert.ok(rendered.includes("https://github.com/example/cursor-byok/commits/v3.0.0"));
});

test("current version release notes render cleanly for GitHub Releases", () => {
  const root = new URL("../../", import.meta.url);
  const { version } = JSON.parse(readFileSync(new URL("apps/desktop/nsh.json", root), "utf8"));
  const rawNotes = readFileSync(new URL(`.github/release-notes/${version}.md`, root), "utf8");
  const rendered = renderGitHubReleaseNotes({
    version,
    repository: "example/cursor-byok",
    rawNotes,
  });
  assert.ok(rendered.includes("## 新增"));
  assert.ok(rendered.includes("## Added"));
  assert.ok(rendered.includes("## 下载安装 / Downloads"));
});
