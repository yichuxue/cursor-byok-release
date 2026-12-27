import { existsSync, lstatSync, readdirSync, readFileSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const LUCIDE_MANIFEST = resolve(REPO_ROOT, "apps/desktop/assets/icons/lucide.json");
const CUSTOM_DIR = resolve(REPO_ROOT, "apps/desktop/assets/icons/custom");
const LUCIDE_ICONS_DIR = resolve(REPO_ROOT, "node_modules/lucide-static/icons");
const OUTPUT_FILE = resolve(REPO_ROOT, "apps/desktop/src/ui/icons.generated.ts");
const TRAY_SOURCE = resolve(REPO_ROOT, "apps/desktop/assets/tray.svg");
const TRAY_FIXTURE = resolve(REPO_ROOT, "apps/desktop/test-fixtures/tray.svg");
const MDI_DIR = resolve(REPO_ROOT, "apps/desktop/assets/mdi");
const DESKTOP_SRC_DIR = resolve(REPO_ROOT, "apps/desktop/src");
const SVG_IMPORT_RE = /\b(?:from|import)\s*\(?\s*(['"])(\.\.?\/[^'"]+\.svg)\1/gi;

const IDENTIFIER_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

export function toCamelCase(stem) {
  if (!stem || typeof stem !== "string") {
    throw new Error(`Invalid icon file stem: ${String(stem)}`);
  }
  const normalized = stem.replace(/[-_]+([a-zA-Z0-9])/g, (_, ch) => ch.toUpperCase());
  if (!IDENTIFIER_RE.test(normalized)) {
    throw new Error(`Icon name "${normalized}" (from "${stem}") is not a valid TypeScript identifier`);
  }
  return normalized;
}

export function normalizeIconSvg(rawSvg, sourceLabel = "svg") {
  const withoutProlog = rawSvg
    .replace(/^\uFEFF/, "")
    .replace(/<\?xml[\s\S]*?\?>/gi, "")
    .replace(/<!--[\s\S]*?-->/g, "")
    .trim();

  const openMatch = withoutProlog.match(/^<svg\b([^>]*)>/i);
  if (!openMatch || !/<\/svg>\s*$/i.test(withoutProlog)) {
    throw new Error(`${sourceLabel}: expected a complete <svg>...</svg> document`);
  }

  let attrs = openMatch[1];
  const fields = [...attrs.matchAll(/\s+([^\s=/>"']+)\s*=\s*(["'])([\s\S]*?)\2/g)];
  if (!fields.some(([, name, , value]) => name === "viewBox" && value.trim())) {
    throw new Error(`${sourceLabel}: <svg> root must declare a non-empty viewBox attribute`);
  }

  attrs = attrs
    .replace(/\s+\bclass\s*=\s*(['"])[^'"]*\1/gi, "")
    .replace(/\s+\bdata-lucide\s*=\s*(['"])[^'"]*\1/gi, "");

  if (!/\bxmlns\s*=/i.test(attrs)) {
    attrs = ` xmlns="http://www.w3.org/2000/svg"${attrs}`;
  }
  if (!/\bwidth\s*=/i.test(attrs)) {
    attrs = `${attrs} width="24"`;
  }
  if (!/\bheight\s*=/i.test(attrs)) {
    attrs = `${attrs} height="24"`;
  }

  const normalizedAttrs = attrs.trim().replace(/\s+/g, " ");
  const normalizedOpenTag = `<svg ${normalizedAttrs}>`;

  const svgBody = withoutProlog.slice(openMatch.index + openMatch[0].length);
  const combined = `${normalizedOpenTag}${svgBody}`
    .replace(/\bstroke\s*=\s*(["'])currentColor\1/gi, 'stroke="black"')
    .replace(/\bfill\s*=\s*(["'])currentColor\1/gi, 'fill="black"')
    .replace(/>\s+</g, "><")
    .trim();

  return `data:image/svg+xml,${encodeURIComponent(combined)}`;
}

export function renderIconsModule(entries) {
  const sorted = [...entries].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const lines = [
    "// GENERATED FILE — DO NOT EDIT.",
    "// Sources: apps/desktop/assets/icons/lucide.json and apps/desktop/assets/icons/custom/*.svg",
    "// Run `npm run icons:sync` from the repository root to regenerate.",
    "",
    "export const ICON_DATA = {",
    ...sorted.map(([name, uri]) => `  ${name}: ${JSON.stringify(uri)},`),
    "} as const;",
    "",
    "export type IconName = keyof typeof ICON_DATA;",
    "",
  ];
  return lines.join("\n");
}

export function collectIcons({
  lucideManifest = LUCIDE_MANIFEST,
  lucideIconsDir = LUCIDE_ICONS_DIR,
  customDir = CUSTOM_DIR,
} = {}) {
  const seen = new Map();

  if (existsSync(lucideManifest)) {
    const manifest = JSON.parse(readFileSync(lucideManifest, "utf8"));
    for (const [name, slug] of Object.entries(manifest)) {
      if (!IDENTIFIER_RE.test(name)) {
        throw new Error(`Invalid icon name "${name}" in ${lucideManifest}`);
      }
      if (typeof slug !== "string" || !slug) {
        throw new Error(`Invalid Lucide slug for "${name}" in ${lucideManifest}`);
      }
      const svgPath = resolve(lucideIconsDir, `${slug}.svg`);
      if (!existsSync(svgPath)) {
        throw new Error(`Lucide icon "${slug}" for "${name}" not found at ${svgPath}`);
      }
      const raw = readFileSync(svgPath, "utf8");
      seen.set(name, normalizeIconSvg(raw, `${slug}.svg`));
    }
  }

  if (existsSync(customDir)) {
    const files = readdirSync(customDir)
      .filter((entry) => entry.endsWith(".svg"))
      .sort();
    for (const file of files) {
      const name = toCamelCase(basename(file, ".svg"));
      if (seen.has(name)) {
        throw new Error(`Custom icon "${file}" collides with icon name "${name}" already in lucide.json`);
      }
      const raw = readFileSync(resolve(customDir, file), "utf8");
      seen.set(name, normalizeIconSvg(raw, file));
    }
  }

  return [...seen.entries()];
}

function syncTrayFixture({ check, traySource, trayFixture }) {
  if (!traySource || !trayFixture || !existsSync(traySource)) {
    return false;
  }
  const sourceBytes = readFileSync(traySource);
  let stat = null;
  try {
    stat = lstatSync(trayFixture);
  } catch {
    stat = null;
  }
  const isSymlink = Boolean(stat?.isSymbolicLink());
  const isUpToDate =
    Boolean(stat) &&
    !isSymlink &&
    readFileSync(trayFixture).equals(sourceBytes);

  if (isUpToDate) {
    return false;
  }
  if (check) {
    throw new Error("apps/desktop/test-fixtures/tray.svg is out of date; run `npm run icons:sync`");
  }
  if (isSymlink) {
    unlinkSync(trayFixture);
  }
  writeFileSync(trayFixture, sourceBytes);
  return true;
}

function resolveExactRelative(fromFile, specifier) {
  let cur = dirname(fromFile);
  for (const seg of specifier.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") cur = dirname(cur);
    else if (!existsSync(cur) || !statSync(cur).isDirectory() || !readdirSync(cur).includes(seg)) {
      throw new Error(`${fromFile}: SVG import "${specifier}" is missing or has mismatched case`);
    } else cur = resolve(cur, seg);
  }
  if (!existsSync(cur) || !statSync(cur).isFile()) throw new Error(`${fromFile}: SVG import "${specifier}" is not a file`);
  return cur;
}

export function verifyLocalIcons({ mdiDir = MDI_DIR, srcDir = DESKTOP_SRC_DIR } = {}) {
  const checked = new Set();
  const checkSvg = (file) => {
    if (!checked.has(file)) { normalizeIconSvg(readFileSync(file, "utf8"), file); checked.add(file); }
  };
  for (const file of readdirSync(mdiDir).filter((f) => f.toLowerCase().endsWith(".svg")).sort()) checkSvg(resolve(mdiDir, file));
  if (checked.size === 0) throw new Error(`No SVG files found in ${mdiDir}`);
  let imports = 0;
  for (const rel of readdirSync(srcDir, { recursive: true }).filter((f) => /\.tsx?$/.test(f)).sort()) {
    const file = resolve(srcDir, rel);
    for (const [, , spec] of readFileSync(file, "utf8").matchAll(SVG_IMPORT_RE)) {
      checkSvg(resolveExactRelative(file, spec));
      imports += 1;
    }
  }
  if (imports === 0) throw new Error(`No relative .svg imports found in ${srcDir}`);
  return { changed: false, count: checked.size, imports };
}

export function runSync(options = {}) {
  const legacy = ["outputFile", "lucideManifest", "lucideIconsDir", "customDir", "traySource", "trayFixture"];
  if (legacy.some((key) => options[key] !== undefined)) return syncLucide(options);
  return verifyLocalIcons(options);
}

function syncLucide({
  check = false,
  outputFile = OUTPUT_FILE,
  lucideManifest = LUCIDE_MANIFEST,
  lucideIconsDir = LUCIDE_ICONS_DIR,
  customDir = CUSTOM_DIR,
  traySource = TRAY_SOURCE,
  trayFixture = TRAY_FIXTURE,
}) {
  const entries = collectIcons({ lucideManifest, lucideIconsDir, customDir });
  const content = renderIconsModule(entries);

  if (check) {
    const current = existsSync(outputFile) ? readFileSync(outputFile, "utf8") : "";
    if (current !== content) {
      throw new Error("icons.generated.ts is out of date; run `npm run icons:sync`");
    }
    syncTrayFixture({ check: true, traySource, trayFixture });
    return { changed: false, count: entries.length };
  }

  let changed = false;
  const current = existsSync(outputFile) ? readFileSync(outputFile, "utf8") : null;
  if (current !== content) {
    writeFileSync(outputFile, content, "utf8");
    changed = true;
  }
  if (syncTrayFixture({ check: false, traySource, trayFixture })) {
    changed = true;
  }
  return { changed, count: entries.length };
}

const isEntrypoint =
  Boolean(process.argv[1]) &&
  fileURLToPath(import.meta.url) === resolve(process.argv[1]);

if (isEntrypoint) {
  const check = process.argv.includes("--check");
  try {
    const result = runSync({ check });
    if (check) {
      console.log(`icons:check ok (${result.count} icons)`);
    } else {
      console.log(`icons:sync ${result.changed ? "updated" : "unchanged"} (${result.count} icons)`);
    }
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
