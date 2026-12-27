import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  cleanReleaseNotes,
  parseArgs,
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

test("release arguments reject ambiguous output and missing values before any I/O", () => {
  const args = ["--version", "3.0.0", "--repository", "sample/.github"];
  assert.deepEqual(parseArgs([...args, "--output", "-release.md", "--notes", "notes.md"]), {
    version: "3.0.0", repository: "sample/.github", output: "-release.md", notes: "notes.md",
  });
  for (const flag of ["--version", "--repository", "--notes", "--output"]) {
    const first = args.includes(flag) ? args : [...args, flag, "first.md"];
    assert.throws(() => parseArgs([...first, flag, "other"]), /Duplicate flag/);
  }
  assert.throws(() => parseArgs([...args, "--output", "--notes"]), /Missing value for --output/);
  assert.throws(() => parseArgs([...args, "--notes"]), /Missing value for --notes/);
  assert.throws(() => parseArgs([...args, "--file", "x"]), /Unknown flag/);
});

test("a dot path segment cannot redirect a release download or commit link", () => {
  for (const repository of ["./name", "../name", "owner/.", "owner/.."]) {
    assert.throws(() => parseArgs(["--version", "3.0.0", "--repository", repository]), /Invalid GitHub repository/);
    assert.throws(
      () => renderGitHubReleaseNotes({ version: "3.0.0", repository, rawNotes: "# Cursor BYOK v3.0.0" }),
      /Invalid GitHub repository/,
    );
  }
});
