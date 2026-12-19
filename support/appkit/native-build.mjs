import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { checkPrivateDirectory } from "./preflight.mjs";

const root = resolve(import.meta.dirname, "../..");
const native = "apps/desktop/ext/cursor-byok-native";
const workspace = "apps/desktop/.nsh/rust";

function copySources(project, path) {
  const source = join(root, path);
  const stat = lstatSync(source);
  if (stat.isDirectory()) {
    for (const name of readdirSync(source)) {
      if (!name.startsWith(".") && !["target", "node_modules"].includes(name)) copySources(project, join(path, name));
    }
    return;
  }
  assert.ok(stat.isFile(), `Expected regular source ${path}`);
  if (path.startsWith(`${workspace}/`) && path.endsWith(".json")) return;
  if (!/\.(toml|rs|lock|sql|md|json|proto|svg|ts|sse)$/.test(path)) return;
  const destination = join(project, path);
  mkdirSync(dirname(destination), { recursive: true });
  if (path.startsWith(`${workspace}/`) && path.endsWith("Cargo.toml")) {
    const sourceManifest = readFileSync(source, "utf8");
    const manifest = sourceManifest.replaceAll(join(root, native), join(project, native));
    assert.ok(!manifest.includes(root), `Unexpected source path in ${path}`);
    writeFileSync(destination, manifest);
  } else {
    copyFileSync(source, destination);
  }
}

function indexPath(name) {
  const lower = name.toLowerCase();
  if (lower.length < 3) return `${lower.length}/${lower}`;
  if (lower.length === 3) return `3/${lower[0]}/${lower}`;
  return `${lower.slice(0, 2)}/${lower.slice(2, 4)}/${lower}`;
}

function cacheRegistry(project) {
  const source = join(homedir(), ".cargo/registry");
  const sources = readdirSync(join(source, "cache"))
    .filter(name => /^(index\.crates\.io|mirrors\.tuna\.tsinghua\.edu\.cn|mirrors\.aliyun\.com|rsproxy\.cn)-[0-9a-f]+$/.test(name));
  const registry = join(project, "cargo/registry");
  const id = "index.crates.io-1949cf8c6b5b557f";
  const cache = join(registry, "cache", id);
  const index = join(registry, "index", id);
  mkdirSync(cache, { recursive: true });
  mkdirSync(index, { recursive: true });
  writeFileSync(join(index, "config.json"), JSON.stringify({ dl: "https://static.crates.io/crates" }));
  const sourceFile = (kind, path) => sources.map(name => join(source, kind, name, path))
    .filter(file => existsSync(file) && realpathSync(file) === file && lstatSync(file).isFile());
  for (const lock of [workspace, native]) {
    const text = readFileSync(join(project, lock, "Cargo.lock"), "utf8");
    const packages = [...text.matchAll(/\[\[package\]\]\nname = "([\w.-]+)"\nversion = "([\w.+-]+)"\nsource = "registry\+https:\/\/github\.com\/rust-lang\/crates.io-index"\nchecksum = "([a-f0-9]{64})"/g)];
    assert.equal(packages.length, text.match(/^source = /gm)?.length);
    for (const [, name, version, checksum] of packages) {
      const entry = join(".cache", indexPath(name));
      const local = join(index, entry);
      if (!existsSync(local) || !readFileSync(local).includes(checksum)) {
        const file = sourceFile("index", entry).filter(file => readFileSync(file).includes(checksum))
          .sort((left, right) => lstatSync(right).size - lstatSync(left).size)[0];
        assert.ok(file, `Missing cached index for ${name}`);
        mkdirSync(dirname(local), { recursive: true });
        copyFileSync(file, local);
      }
      const archive = `${name}-${version}.crate`;
      if (existsSync(join(cache, archive))) continue;
      const [file] = sourceFile("cache", archive);
      if (!file) continue;
      const contents = readFileSync(file);
      assert.equal(createHash("sha256").update(contents).digest("hex"), checksum, archive);
      writeFileSync(join(cache, archive), contents);
    }
  }
  console.log(`Verified ${readdirSync(cache).length} cached public packages against Cargo.lock`);
}

export function prepareBuild(project) {
  checkPrivateDirectory(project);
  assert.match(project, /^\/private\/tmp\/cursor-byok-native-[\w-]+$/);
  assert.deepEqual(readdirSync(project), []);
  for (const source of [
    "server/Cargo.toml", "server/build.rs", "server/src", "server/migrations",
    "protocols/cursor", native, workspace,
  ]) copySources(project, source);
  if (existsSync(join(root, "server/prompt"))) copySources(project, "server/prompt");
  const credentials = readFileSync(join(project, "server/src/store/credentials/mod.rs"), "utf8");
  assert.match(credentials, /enum Backend \{\s*#\[default\]\s*Unavailable,/);
  const path = join(project, native, "src/runtime.rs");
  const source = readFileSync(path, "utf8");
  const call = "DesktopGateway::open(&path, self.version.clone(), self.changes.clone())";
  assert.equal(source.split(call).length, 2);
  writeFileSync(path, source.replace(call,
    "DesktopGateway::open_with_credentials(&path, self.version.clone(), self.changes.clone(), cursor_server::store::Credentials::default())"));
  cacheRegistry(project);
}

export function enableTestMount(project) {
  checkPrivateDirectory(project);
  assert.match(project, /^\/private\/tmp\/cursor-byok-native-[\w-]+$/);
  const path = join(project, native, "src/runtime.rs");
  assert.equal(realpathSync(path), path);
  const source = readFileSync(path, "utf8");
  const backend = "cursor_server::store::Credentials::default()";
  assert.equal(source.split(backend).length, 2);
  const mount = join(project, "appkit-test-mount");
  mkdirSync(mount, { mode: 0o700 });
  checkPrivateDirectory(mount);
  writeFileSync(path, source.replace(backend,
    `cursor_server::store::Credentials::provision(std::path::PathBuf::from(${JSON.stringify(mount)}))`));
}

export function isolatedRunner(project, toolchain, cli) {
  checkPrivateDirectory(project);
  assert.match(project, /^\/private\/tmp\/cursor-byok-native-[\w-]+$/);
  const tools = realpathSync(toolchain);
  for (const binary of [cli, join(tools, "bin/cargo"), join(tools, "bin/rustc")]) {
    assert.equal(realpathSync(binary), binary);
    assert.ok(lstatSync(binary).isFile());
  }
  const desktop = join(project, "apps/desktop");
  checkPrivateDirectory(desktop);
  const developer = "/Library/Developer/CommandLineTools";
  const home = join(project, "build-home");
  const temporary = join(project, "build-tmp");
  mkdirSync(home, { mode: 0o700, recursive: true });
  mkdirSync(temporary, { mode: 0o700, recursive: true });
  return function run(command, args, runtime) {
    assert.ok(command === "cargo" || command === cli);
    const user = runtime?.home ?? home;
    const temp = runtime?.temporary ?? temporary;
    for (const path of [user, temp]) {
      assert.equal(dirname(path), runtime ? desktop : project);
      checkPrivateDirectory(path);
    }
    const sandbox = `
      (version 1)
      (allow default)
      (deny network-outbound (remote ip "*:*"))
      ${runtime ? '(allow network-outbound (remote ip "localhost:*"))' : ""}
      (deny file-read* (subpath (param "USER_HOME")))
      (allow file-read* (subpath (param "TOOLS")) (literal (param "CLI")) (subpath (param "RUNTIME")))
      (deny file-write* (require-not (subpath (param "PROJECT"))))
      (allow file-write* (literal "/dev/null"))
    `;
    const result = spawnSync("/usr/bin/sandbox-exec", [
      "-D", `PROJECT=${project}`, "-D", `USER_HOME=${homedir()}`, "-D", `TOOLS=${tools}`,
      "-D", `CLI=${cli}`, "-D", `RUNTIME=${resolve(cli, "../../runtime")}`,
      "-p", sandbox, command === "cargo" ? join(tools, "bin/cargo") : command, ...args,
    ], {
      cwd: desktop,
      env: {
        HOME: user, CFFIXED_USER_HOME: user, TMPDIR: `${temp}/`,
        PATH: `${tools}/bin:${developer}/usr/bin:/usr/bin:/bin:/usr/sbin:/sbin`,
        CARGO_HOME: join(project, "cargo"), CARGO_NET_OFFLINE: "true", CARGO_TARGET_DIR: join(desktop, "target"),
        CARGO_BUILD_JOBS: "6", CARGO_INCREMENTAL: "0", CARGO_PROFILE_DEV_DEBUG: "0",
        DEVELOPER_DIR: developer, SDKROOT: `${developer}/SDKs/MacOSX.sdk`,
      },
      stdio: "inherit",
    });
    if (result.error) throw result.error;
    assert.equal(result.status, 0, `Isolated ${command} failed`);
  };
}

export function checkHostDependencies(run) {
  run("cargo", ["tree", "--offline", "--locked", "--manifest-path", ".nsh/rust/Cargo.toml",
    "--depth", "0", "-p", "nsh-app-cursor-byok-native-macos-host"]);
}
