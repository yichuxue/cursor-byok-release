import assert from "node:assert/strict";

const requiredName = "Cursor BYOK";
const requiredId = "dev.cursorbyok.desktop";
const requiredCrateName = "nsh-app-cursor-byok";

export function checkDesktopIdentity(nsh) {
  assert.ok(nsh !== null && typeof nsh === "object" && !Array.isArray(nsh), "apps/desktop/nsh.json must be a JSON object");
  assert.ok(nsh.name === requiredName, `apps/desktop/nsh.json name must be "${requiredName}"`);
  assert.ok(nsh.id === requiredId, `apps/desktop/nsh.json id must be "${requiredId}"`);
  assert.ok(typeof nsh.version === "string" && /^\d+\.\d+\.\d+$/.test(nsh.version),
    "apps/desktop/nsh.json version must be stable SemVer");
  assert.ok(Number.isSafeInteger(nsh.build) && nsh.build > 0,
    "apps/desktop/nsh.json build must be a positive safe integer");
  assert.ok(nsh.singleInstance === true, "apps/desktop/nsh.json singleInstance must be true");
  assert.ok(nsh.rust === ".", 'apps/desktop/nsh.json must declare rust as "."');
  assert.ok(typeof nsh.icon === "string" && nsh.icon.length > 0, "apps/desktop/nsh.json must declare icon");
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

export function checkDesktopCrateManifest(desktopToml, expectedVersion) {
  const file = "apps/desktop/Cargo.toml";
  const pkg = readTomlSection(desktopToml, file, "[package]", ["name", "version"]);
  assert.equal(pkg.get("name"), `"${requiredCrateName}"`, `${file} [package] name must be "${requiredCrateName}"`);
  const versionRaw = pkg.get("version") ?? "";
  assert.match(versionRaw, /^"\d+\.\d+\.\d+"$/, `${file} [package] version must be stable SemVer`);
  const version = versionRaw.slice(1, -1);
  if (expectedVersion !== undefined) {
    assert.equal(version, expectedVersion, `${file} [package] version must match apps/desktop/nsh.json (${expectedVersion})`);
  }

  const deps = readTomlSection(desktopToml, file, "[dependencies]", ["nsh-core", "nsh-base"]);
  const nshCoreRaw = deps.get("nsh-core") ?? "";
  const nshCoreMatch = nshCoreRaw.match(/^"=(\d+\.\d+\.\d+)"$/);
  assert.ok(nshCoreMatch, `${file} must pin nsh-core to an exact version`);
  const nshVersion = nshCoreMatch[1];
  assert.equal(deps.get("nsh-base"), `"=${nshVersion}"`, `${file} must pin nsh-base to match nsh-core (${nshVersion})`);

  return { version, nshVersion };
}
