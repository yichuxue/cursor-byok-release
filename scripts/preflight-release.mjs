import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

// The local half of the release gate: the same checks CI runs on this host,
// plus the Git conditions a tag needs before it exists. Cross-platform clippy
// and the package builds stay in CI; see .github/workflows/ci.yml and RELEASING.md.
const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const APP_ROOT = resolve(REPO_ROOT, "apps/desktop");

const say = (message) => console.log(`\n[preflight] ${message}`);
const pass = (message) => console.log(`[preflight] ok  ${message}`);

function fail(message) {
  console.error(`\n[preflight] FAILED  ${message}`);
  process.exit(1);
}

function capture(command, args) {
  const result = spawnSync(command, args, { cwd: REPO_ROOT, encoding: "utf8" });
  if (result.error) {
    fail(`cannot run ${command}: ${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`${command} ${args.join(" ")} exited ${result.status}:\n${result.stderr.trim()}`);
  }
  return result.stdout.trim();
}

function run(label, command, args, { cwd = REPO_ROOT, shell = false } = {}) {
  say(label);
  const result = spawnSync(command, args, { cwd, stdio: "inherit", shell });
  if (result.error) {
    fail(`${label}: cannot run ${command}: ${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`${label} exited ${result.status}`);
  }
}

function requireVersion(actual, expected, tool) {
  if (actual !== expected) {
    fail(`${tool} is ${actual || "unknown"}, but the repository pins ${expected}`);
  }
  pass(`${tool} ${actual}`);
}

const args = process.argv.slice(2);
if (args.length) {
  fail(`usage: npm run preflight   (unexpected arguments: ${args.join(" ")})`);
}

// 1. The Git shape a release tag needs: on main, clean, and a descendant of
// origin/main so the tag's commit is contained in origin/main once pushed.
say("checking the Git state");
capture("git", ["fetch", "--quiet", "origin", "main"]);
const branch = capture("git", ["symbolic-ref", "--short", "HEAD"]);
if (branch !== "main") {
  fail(`releases are tagged on main, but HEAD is on ${branch}`);
}
const dirty = capture("git", ["status", "--porcelain"]);
if (dirty) {
  fail(`the working tree is not clean; commit or stash first:\n${dirty}`);
}
const behind = spawnSync("git", ["merge-base", "--is-ancestor", "origin/main", "HEAD"], {
  cwd: REPO_ROOT,
});
if (behind.status !== 0) {
  fail("HEAD is not a descendant of origin/main; rebase onto origin/main before releasing");
}
pass(`clean main at ${capture("git", ["rev-parse", "--short", "HEAD"])}`);

// 2. One version for the app, the crate, the lockfile, the notes and the tag.
say("checking the release version");
const app = JSON.parse(readFileSync(resolve(APP_ROOT, "nsh.json"), "utf8"));
const version = app.version;
const tag = `v${version}`;
const localTag = spawnSync("git", ["rev-parse", "--verify", "--quiet", `refs/tags/${tag}`], {
  cwd: REPO_ROOT,
});
if (localTag.status === 0) {
  fail(`${tag} already exists locally; bump the version instead of reusing a tag`);
}
if (capture("git", ["ls-remote", "--tags", "origin", `refs/tags/${tag}`]) !== "") {
  fail(`${tag} already exists on origin; bump the version instead of reusing a tag`);
}
const hasUpstream =
  spawnSync("git", ["remote", "get-url", "upstream"], { cwd: REPO_ROOT }).status === 0;
if (hasUpstream && capture("git", ["ls-remote", "--tags", "upstream", `refs/tags/${tag}`]) !== "") {
  fail(`${tag} already exists on upstream; bump the version instead of reusing a tag`);
}
pass(`${app.name} ${version} build ${app.build}, ${tag} does not exist`);

// 3. The host NSH CLI must match the pinned version in apps/desktop/Cargo.toml:
// nsh rewrites `.nsh/rust` and Cargo resolves `nsh-*` by that exact version.
say("checking the host toolchain");
const pinnedNsh = readFileSync(resolve(APP_ROOT, "Cargo.toml"), "utf8").match(
  /^nsh-core = "=?([^"]+)"/m,
)?.[1];
const localNsh = capture("nsh", ["--version"]).match(/^nsh (\d+\.\d+\.\d+)/)?.[1];
const localRust = capture("rustc", ["--version"]).match(/^rustc (\d+\.\d+\.\d+)/)?.[1];
if (!pinnedNsh) {
  fail("cannot read the pinned nsh version from apps/desktop/Cargo.toml");
}
requireVersion(localNsh, pinnedNsh, "nsh");
if (!localRust) {
  fail("cannot read the local rustc version");
}
pass(`Rust ${localRust}`);

// 4. Everything CI's `repository`, `rust`, and `desktop-nsh` jobs run for this
// host, in order.
const scriptTests = readdirSync(resolve(REPO_ROOT, ".github/scripts"))
  .filter((name) => name.endsWith(".test.mjs"))
  .sort()
  .map((name) => `.github/scripts/${name}`);

run("release configuration", "node", [".github/scripts/check-release.mjs", "--tag", tag]);
if (existsSync(resolve(REPO_ROOT, "node_modules/lucide-static"))) {
  run("generated desktop icons", "npm", ["run", "icons:check"], { shell: true });
  run("icon sync script", "npm", ["run", "icons:test"], { shell: true });
} else {
  console.log("[preflight] skip generated desktop icons (node_modules/lucide-static not installed)");
}
run("release script tests", "node", ["--test", ...scriptTests]);
run("release tooling tests", "python3", [
  "-B",
  "-m",
  "unittest",
  "discover",
  "-s",
  "support/release",
  "-p",
  "test_*.py",
]);
run("Rust formatting", "cargo", ["fmt", "--all", "--", "--check"]);
run("clippy", "cargo", [
  "clippy",
  "--locked",
  "--workspace",
  "--all-targets",
  "--",
  "-D",
  "warnings",
]);
run("workspace tests", "cargo", [
  "test",
  "--locked",
  "--workspace",
  "--all-targets",
  "--exclude",
  "nsh-app-cursor-byok",
]);
run("desktop library tests", "cargo", [
  "test",
  "--locked",
  "-p",
  "nsh-app-cursor-byok",
  "--lib",
]);
run("app check", "nsh", ["check"], { cwd: APP_ROOT });
run("app tests", "nsh", ["test"], { cwd: APP_ROOT });
run("app build", "nsh", ["build"], { cwd: APP_ROOT });

console.log(`
[preflight] PASSED  ${app.name} ${version} at ${capture("git", ["rev-parse", "HEAD"])}

Next, and only after this passes:
  1. git push origin main
  2. python3 -B support/release/release.py check-sync
     (confirm origin and mirror main match this commit, then wait for main CI to pass)
  3. git tag -a ${tag} -m "${app.name} ${version}" && git push origin ${tag}
  4. python3 -B support/release/release.py check-sync --require-tag
     (verify local, origin, and mirror tags all point to this commit)

This gate only proves this host. Cross-platform clippy, macOS arm64/x64 DMG
notarization, Windows x64 NSIS packaging, and Aliyun OSS publication run in CI
(or via make release-* locally; see RELEASING.md).
`);