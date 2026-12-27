import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SEMVER_RE = /^\d+\.\d+\.\d+$/;
const REPO_RE = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;
const DOT_SEGMENTS = new Set([".", ".."]);
const FLAG_OPTIONS = new Map([
  ["--version", "version"],
  ["--repository", "repository"],
  ["--notes", "notes"],
  ["--output", "output"],
]);

function assertValidVersion(version) {
  assert.match(version, SEMVER_RE, `Invalid release version: ${version}`);
}

function assertValidRepository(repository) {
  assert.match(repository, REPO_RE, `Invalid GitHub repository: ${repository}`);
  const [owner, repo] = repository.split("/");
  assert.ok(
    !DOT_SEGMENTS.has(owner) && !DOT_SEGMENTS.has(repo),
    `Invalid GitHub repository: ${repository}`,
  );
}

export function releaseAssets(version) {
  assertValidVersion(version);
  const prefix = `cursor-byok-${version}`;
  return [
    `${prefix}-macos-arm64.dmg`,
    `${prefix}-macos-aarch64.app.tar.gz`,
    `${prefix}-macos-x64.dmg`,
    `${prefix}-macos-x86_64.app.tar.gz`,
    `${prefix}-windows-x64-setup.exe`,
    `${prefix}-windows-amd64.zip`,
  ];
}

export function cleanReleaseNotes(rawNotes, version) {
  assertValidVersion(version);
  const lines = rawNotes.replace(/\r\n/g, "\n").split("\n");
  assert.equal(
    lines[0],
    `# Cursor BYOK v${version}`,
    `Release notes must begin with "# Cursor BYOK v${version}"`,
  );
  return lines
    .slice(1)
    .filter((line) => !/^<!--\s*\/?lang:[A-Za-z0-9-]+\s*-->$/.test(line.trim()))
    .join("\n")
    .trim();
}

export function renderGitHubReleaseNotes({ version, repository, rawNotes }) {
  assertValidVersion(version);
  assertValidRepository(repository);

  const tag = `v${version}`;
  const baseUrl = `https://github.com/${repository}/releases/download/${tag}`;
  const prefix = `cursor-byok-${version}`;
  const body = cleanReleaseNotes(rawNotes, version);

  return [
    body,
    "",
    "---",
    "",
    "## 下载安装 / Downloads",
    "",
    "| 平台 / Platform | 安装包 / Installer | 归档包 / Archive |",
    "| --- | --- | --- |",
    `| macOS Apple Silicon (arm64) | [\`${prefix}-macos-arm64.dmg\`](${baseUrl}/${prefix}-macos-arm64.dmg) | [\`${prefix}-macos-aarch64.app.tar.gz\`](${baseUrl}/${prefix}-macos-aarch64.app.tar.gz) |`,
    `| macOS Intel (x64) | [\`${prefix}-macos-x64.dmg\`](${baseUrl}/${prefix}-macos-x64.dmg) | [\`${prefix}-macos-x86_64.app.tar.gz\`](${baseUrl}/${prefix}-macos-x86_64.app.tar.gz) |`,
    `| Windows x64 | [\`${prefix}-windows-x64-setup.exe\`](${baseUrl}/${prefix}-windows-x64-setup.exe) | [\`${prefix}-windows-amd64.zip\`](${baseUrl}/${prefix}-windows-amd64.zip) |`,
    "",
    `- **SHA-256 校验 / Checksums**: [\`SHA256SUMS.txt\`](${baseUrl}/SHA256SUMS.txt)`,
    `- **应用内自动更新 / In-app auto-updates**: 通过阿里云 OSS 签名通道同步发布（\`latest.json\` + Ed25519 \`latest.json.sig\`）。Published simultaneously on the signed Aliyun OSS update channel.`,
    `- **完整提交记录 / Full Commits**: https://github.com/${repository}/commits/${tag}`,
    "",
  ].join("\n");
}

export function parseArgs(argv) {
  const options = {};
  for (let i = 0; i < argv.length; i += 2) {
    const flag = argv[i];
    const key = FLAG_OPTIONS.get(flag);
    if (!key) {
      throw new Error(`Unknown flag: ${flag}`);
    }
    assert.equal(options[key], undefined, `Duplicate flag: ${flag}`);
    const value = argv[i + 1];
    assert.ok(value, `Missing value for ${flag}`);
    assert.ok(!value.startsWith("--"), `Missing value for ${flag}: unexpected flag ${value}`);
    options[key] = value;
  }
  assert.ok(options.version, "--version is required");
  assert.ok(options.repository, "--repository is required");
  assertValidVersion(options.version);
  assertValidRepository(options.repository);
  return options;
}

const isEntrypoint =
  Boolean(process.argv[1]) &&
  fileURLToPath(import.meta.url) === resolve(process.argv[1]);

if (isEntrypoint) {
  const { version, repository, notes, output } = parseArgs(process.argv.slice(2));
  const notesPath = notes ?? resolve(process.cwd(), `.github/release-notes/${version}.md`);
  const rawNotes = readFileSync(notesPath, "utf8");
  const rendered = renderGitHubReleaseNotes({ version, repository, rawNotes });
  if (output) {
    writeFileSync(output, rendered, "utf8");
  } else {
    process.stdout.write(rendered);
  }
}
