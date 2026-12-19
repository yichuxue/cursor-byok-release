import assert from "node:assert/strict";
import { copyFileSync, readdirSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";

export function checkPrivateDirectory(path) {
  assert.equal(realpathSync(path), path);
  const stat = statSync(path);
  assert.ok(stat.isDirectory());
  assert.equal(stat.uid, process.getuid());
  assert.equal(stat.mode & 0o777, 0o700);
}

export function prepareGuard(project, temporary, id, entry) {
  checkPrivateDirectory(project);
  assert.match(id, /^dev\.cursorbyok\.appkit\.test-[0-9a-f-]{36}$/);
  assert.ok(["WrongDirectory", "WrongId", "NativeEntry", "DesktopEntry"].includes(entry));
  assert.equal(dirname(temporary), project);
  assert.match(basename(temporary), /^tmp(-[\w-]+)?$/);
  checkPrivateDirectory(temporary);
  assert.deepEqual(readdirSync(temporary), []);
  const expected = entry === "WrongDirectory" ? join(temporary, "other") : temporary;
  const expectedId = entry === "WrongId" ? `${id}-other` : id;
  const load = entry === "DesktopEntry"
    ? 'async () => { await import("./App"); await import("./Database"); }'
    : '() => import("./Preflight")';
  writeFileSync(join(project, `${entry}.tsx`), [
    'import { assertIsolation, blocked } from "./Isolation";',
    `void assertIsolation(${JSON.stringify(expectedId)}, ${JSON.stringify(expected)}).then(${load}, blocked);`,
  ].join("\n"));
  return () => {
    checkPrivateDirectory(temporary);
    assert.ok(readdirSync(temporary).every(file => !file.startsWith("nsh-test-")));
  };
}

export function preparePreflight(project, temporary, manifest) {
  checkPrivateDirectory(project);
  const { id, name, version, build, window, dependencies } = manifest;
  writeFileSync(join(project, "nsh.json"), JSON.stringify({
    id, name, version, build, dependencies, window: { ...window, defaultSize: window.minSize },
    capabilities: { fs: { read: ["${dataDir}"] }, windows: { kinds: ["normal"], levels: ["normal"], max: 1 } },
  }));
  for (const file of ["Isolation.tsx", "Preflight.test.tsx", "Preflight.tsx"]) {
    copyFileSync(join(import.meta.dirname, file), join(project, file));
  }
  copyFileSync(join(import.meta.dirname, "Preflight.tsx"), join(project, "App.tsx"));
  prepareGuard(project, temporary, id, "WrongId");
  prepareGuard(project, temporary, id, "WrongDirectory");
  return prepareGuard(project, temporary, id, "NativeEntry");
}
