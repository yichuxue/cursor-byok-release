import assert from "node:assert/strict";

const requiredName = "Cursor BYOK";
const requiredId = "dev.cursorbyok.desktop";
const nativeDependencyPath = "ext/cursor-byok-native";

export function checkDesktopIdentity(nsh) {
  assert.ok(nsh !== null && typeof nsh === "object" && !Array.isArray(nsh), "apps/desktop/nsh.json must be a JSON object");
  assert.ok(nsh.name === requiredName, `apps/desktop/nsh.json name must be "${requiredName}"`);
  assert.ok(nsh.id === requiredId, `apps/desktop/nsh.json id must be "${requiredId}"`);
  assert.ok(typeof nsh.version === "string" && /^\d+\.\d+\.\d+$/.test(nsh.version),
    "apps/desktop/nsh.json version must be stable SemVer");
  assert.ok(Number.isSafeInteger(nsh.build) && nsh.build > 0,
    "apps/desktop/nsh.json build must be a positive safe integer");
  assert.ok(nsh.singleInstance === true, "apps/desktop/nsh.json singleInstance must be true");
  assert.ok(nsh.dependencies?.["cursor-byok-native"]?.path === nativeDependencyPath,
    `apps/desktop/nsh.json must declare cursor-byok-native at "${nativeDependencyPath}"`);
}

function readTomlSection(toml, file, targetSection, allowedKeys) {
  let currentSection;
  let fields;
  for (const rawLine of toml.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    if (line.startsWith("[")) {
      currentSection = line;
      if (currentSection === targetSection) {
        assert.ok(!fields, `${file} must declare ${targetSection} only once`);
        fields = new Map();
      }
      continue;
    }
    if (currentSection !== targetSection) continue;
    const entry = line.match(/^([A-Za-z0-9_-]+)\s*=\s*(.*)$/);
    if (!entry) continue;
    const [, key, value] = entry;
    if (!allowedKeys.includes(key)) continue;
    assert.ok(!fields.has(key), `${file} ${targetSection} must declare ${key} only once`);
    fields.set(key, value);
  }
  assert.ok(fields, `${file} must declare ${targetSection}`);
  return fields;
}

export function checkServerAndNativeManifests(serverToml, nativeToml) {
  const serverPkg = readTomlSection(serverToml, "server/Cargo.toml", "[package]", ["name", "version"]);
  assert.equal(serverPkg.get("name"), '"cursor-server"', 'server/Cargo.toml [package] name must be "cursor-server"');
  assert.match(serverPkg.get("version") ?? "", /^"\d+\.\d+\.\d+"$/, "server/Cargo.toml [package] version must be stable SemVer");

  const serverLib = readTomlSection(serverToml, "server/Cargo.toml", "[lib]", ["name"]);
  assert.equal(serverLib.get("name"), '"cursor_server"', 'server/Cargo.toml [lib] name must be "cursor_server"');

  const nativePkg = readTomlSection(nativeToml, "apps/desktop/ext/cursor-byok-native/Cargo.toml", "[package]", ["name", "version"]);
  assert.equal(nativePkg.get("name"), '"cursor-byok-native"',
    'apps/desktop/ext/cursor-byok-native/Cargo.toml [package] name must be "cursor-byok-native"');
  assert.match(nativePkg.get("version") ?? "", /^"\d+\.\d+\.\d+"$/,
    "apps/desktop/ext/cursor-byok-native/Cargo.toml [package] version must be stable SemVer");

  const nativeDeps = readTomlSection(
    nativeToml,
    "apps/desktop/ext/cursor-byok-native/Cargo.toml",
    "[dependencies]",
    ["cursor-server", "nsh-core"],
  );
  assert.match(nativeDeps.get("cursor-server") ?? "", /path\s*=\s*"\.\.\/\.\.\/\.\.\/\.\.\/server"/,
    "apps/desktop/ext/cursor-byok-native/Cargo.toml must depend on ../../../../server");
  assert.match(nativeDeps.get("nsh-core") ?? "", /^"=\d+\.\d+\.\d+"$/,
    "apps/desktop/ext/cursor-byok-native/Cargo.toml must pin nsh-core to an exact version");
}
