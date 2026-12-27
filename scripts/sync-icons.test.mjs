import assert from "node:assert/strict";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import {
  normalizeIconSvg,
  renderIconsModule,
  runSync,
  toCamelCase,
} from "./sync-icons.mjs";

test("toCamelCase converts kebab-case and preserves camelCase", () => {
  assert.equal(toCamelCase("chevron-down"), "chevronDown");
  assert.equal(toCamelCase("eye_off"), "eyeOff");
  assert.equal(toCamelCase("eyeOff"), "eyeOff");
  assert.equal(toCamelCase("cursor"), "cursor");
  assert.throws(() => toCamelCase("123-bad"), /valid TypeScript identifier/);
});

test("normalizeIconSvg cleans metadata, replaces currentColor, and encodes URI", () => {
  const raw = `<?xml version="1.0" encoding="UTF-8"?>
<!-- @license lucide-static -->
<svg
  class="lucide lucide-plus"
  data-lucide="plus"
  xmlns="http://www.w3.org/2000/svg"
  width="24"
  height="24"
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="2"
>
  <path d="M5 12h14" />
</svg>`;
  const uri = normalizeIconSvg(raw, "plus.svg");
  assert.ok(uri.startsWith("data:image/svg+xml,"));
  const decoded = decodeURIComponent(uri.slice("data:image/svg+xml,".length));
  assert.ok(!decoded.includes("<!--"));
  assert.ok(!decoded.includes("<?xml"));
  assert.ok(!decoded.includes("class="));
  assert.ok(!decoded.includes("data-lucide="));
  assert.ok(decoded.includes('stroke="black"'));
  assert.ok(!decoded.includes("currentColor"));
  assert.ok(decoded.includes("><path"));
});

test("normalizeIconSvg inserts missing xmlns/width/height and rejects invalid SVGs", () => {
  const minimal = '<svg viewBox="0 0 24 24"><path d="M0 0h24" fill="currentColor"/></svg>';
  const decoded = decodeURIComponent(
    normalizeIconSvg(minimal, "minimal.svg").slice("data:image/svg+xml,".length),
  );
  assert.ok(decoded.includes('xmlns="http://www.w3.org/2000/svg"'));
  assert.ok(decoded.includes('width="24"'));
  assert.ok(decoded.includes('height="24"'));
  assert.ok(decoded.includes('fill="black"'));

  assert.throws(() => normalizeIconSvg("<div>nope</div>", "bad.svg"), /<svg>/);
  assert.throws(() => normalizeIconSvg("<svg><path/></svg>", "noviewbox.svg"), /viewBox/);
});

test("renderIconsModule outputs deterministic sorted TypeScript", () => {
  const ts = renderIconsModule([
    ["trash", "data:image/svg+xml,trash"],
    ["box", "data:image/svg+xml,box"],
  ]);
  const boxIdx = ts.indexOf("  box:");
  const trashIdx = ts.indexOf("  trash:");
  assert.ok(boxIdx !== -1 && trashIdx !== -1 && boxIdx < trashIdx);
  assert.ok(ts.includes("export const ICON_DATA = {"));
  assert.ok(ts.includes("export type IconName = keyof typeof ICON_DATA;"));
});

test("runSync --check passes for up-to-date output and detects drift", () => {
  const root = mkdtempSync(join(tmpdir(), "icons-sync-test-"));
  try {
    const lucideIconsDir = join(root, "lucide");
    const customDir = join(root, "custom");
    const manifest = join(root, "lucide.json");
    const outputFile = join(root, "icons.generated.ts");
    mkdirSync(lucideIconsDir, { recursive: true });
    mkdirSync(customDir, { recursive: true });

    writeFileSync(
      join(lucideIconsDir, "plus.svg"),
      '<svg viewBox="0 0 24 24" stroke="currentColor"><path d="M12 5v14"/></svg>',
    );
    writeFileSync(
      join(customDir, "my-mark.svg"),
      '<svg viewBox="0 0 24 24" stroke="currentColor"><circle cx="12" cy="12" r="4"/></svg>',
    );
    writeFileSync(manifest, JSON.stringify({ plus: "plus" }));

    assert.throws(
      () =>
        runSync({
          check: true,
          outputFile,
          lucideManifest: manifest,
          lucideIconsDir,
          customDir,
          traySource: null,
          trayFixture: null,
        }),
      /out of date/,
    );

    const synced = runSync({
      outputFile,
      lucideManifest: manifest,
      lucideIconsDir,
      customDir,
      traySource: null,
      trayFixture: null,
    });
    assert.equal(synced.changed, true);
    assert.equal(synced.count, 2);

    const checked = runSync({
      check: true,
      outputFile,
      lucideManifest: manifest,
      lucideIconsDir,
      customDir,
      traySource: null,
      trayFixture: null,
    });
    assert.equal(checked.changed, false);
    assert.equal(checked.count, 2);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("runSync keeps tray.svg fixture synced as a regular file and rejects symlinks", () => {
  const root = mkdtempSync(join(tmpdir(), "icons-tray-test-"));
  try {
    const lucideIconsDir = join(root, "lucide");
    const customDir = join(root, "custom");
    const manifest = join(root, "lucide.json");
    const outputFile = join(root, "icons.generated.ts");
    const traySource = join(root, "assets-tray.svg");
    const trayFixture = join(root, "fixture-tray.svg");
    mkdirSync(lucideIconsDir, { recursive: true });
    mkdirSync(customDir, { recursive: true });
    writeFileSync(manifest, "{}");
    runSync({
      outputFile,
      lucideManifest: manifest,
      lucideIconsDir,
      customDir,
      traySource: null,
      trayFixture: null,
    });
    writeFileSync(traySource, '<svg viewBox="0 0 32 32"><path d="M0 0"/></svg>');
    symlinkSync(traySource, trayFixture);

    assert.throws(
      () =>
        runSync({
          check: true,
          outputFile,
          lucideManifest: manifest,
          lucideIconsDir,
          customDir,
          traySource,
          trayFixture,
        }),
      /tray\.svg is out of date/,
    );

    const synced = runSync({
      outputFile,
      lucideManifest: manifest,
      lucideIconsDir,
      customDir,
      traySource,
      trayFixture,
    });
    assert.equal(synced.changed, true);
    assert.equal(readFileSync(trayFixture, "utf8"), readFileSync(traySource, "utf8"));

    const checked = runSync({
      check: true,
      outputFile,
      lucideManifest: manifest,
      lucideIconsDir,
      customDir,
      traySource,
      trayFixture,
    });
    assert.equal(checked.changed, false);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("repository MDI assets and desktop SVG imports pass check and sync without generating files", () => {
  const checked = runSync({ check: true });
  assert.ok(checked.count > 0 && checked.imports > 0);
  assert.deepEqual(runSync({ check: false }), { changed: false, count: checked.count, imports: checked.imports });
  assert.equal(existsSync(new URL("../apps/desktop/src/ui/icons.generated.ts", import.meta.url)), false);
});

test("default runSync rejects missing, case-mismatched, and invalid local SVGs", () => {
  const root = mkdtempSync(join(tmpdir(), "icons-local-test-"));
  try {
    const mdiDir = join(root, "assets/mdi");
    const srcDir = join(root, "src/ui");
    const srcFile = join(srcDir, "Sample.tsx");
    const validSvg = '<svg viewBox="0 0 24 24"><path d="M0 0h24"/></svg>';
    mkdirSync(mdiDir, { recursive: true });
    mkdirSync(srcDir, { recursive: true });
    assert.throws(() => runSync({ check: true, mdiDir, srcDir }), /No SVG files/);
    writeFileSync(join(mdiDir, "check.svg"), validSvg);
    writeFileSync(srcFile, 'import icon from "../../assets/mdi/missing.svg";\n');
    assert.throws(() => runSync({ check: true, mdiDir, srcDir }), /missing or has mismatched case/);
    writeFileSync(srcFile, 'import icon from "../../assets/mdi/Check.svg";\n');
    assert.throws(() => runSync({ check: true, mdiDir, srcDir }), /missing or has mismatched case/);
    writeFileSync(srcFile, 'import icon from "../../assets/mdi/check.svg";\n');
    writeFileSync(join(mdiDir, "broken.svg"), '<svg viewBox="   " width="24"><path d="M0 0"/></svg>');
    assert.throws(() => runSync({ check: true, mdiDir, srcDir }), /viewBox/);
    writeFileSync(join(mdiDir, "broken.svg"), '<svg data-viewBox="0 0 24 24" aria-label="fake viewBox=\'one\'"></svg>');
    assert.throws(() => runSync({ check: true, mdiDir, srcDir }), /viewBox/);
    writeFileSync(join(mdiDir, "broken.svg"), '<div><svg viewBox="0 0 24 24"></svg></div>');
    assert.throws(() => runSync({ check: true, mdiDir, srcDir }), /<svg>/);
    writeFileSync(join(mdiDir, "broken.svg"), validSvg);
    assert.deepEqual(runSync({ check: false, mdiDir, srcDir }), { changed: false, count: 2, imports: 1 });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
