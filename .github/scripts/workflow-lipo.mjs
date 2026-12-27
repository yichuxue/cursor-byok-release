import assert from "node:assert/strict";

const SHELL_TOKEN = /"[^"'\\]*"|'[^'"\\]*'|[^\s"'\\]+/;
const LIPO_VERIFY_LINE = new RegExp(`^lipo\\s+(${SHELL_TOKEN.source})\\s+-verify_arch\\s+(${SHELL_TOKEN.source})$`);
const LITERAL_ARCHES = new Set(["arm64", "arm64e", "x86_64", "x86_64h"]);
const VALID_ARCHES = new Set([...LITERAL_ARCHES, "$arch", "${arch}"]);
const ARCH_LIKE = new Set([...VALID_ARCHES, "aarch64"]);
const PATH_VAR = /\$[A-Za-z_][A-Za-z0-9_]*|\$\{[A-Za-z_][A-Za-z0-9_]*\}/g;
const UNQUOTED_BINARY_PATH = /^[A-Za-z0-9._/@+:-]+$/;
const QUOTED_BINARY_PATH = /^[ A-Za-z0-9._/@+:-]+$/;
const CONVENTION_HINT =
  "expected single-line convention `lipo <binary> -verify_arch <arch>` (update checkWorkflowLipoVerifyArch if intentionally changed)";

function parseToken(token) {
  if (token.length >= 2 && token.startsWith('"') && token.endsWith('"')) {
    return { quote: '"', value: token.slice(1, -1) };
  }
  if (token.length >= 2 && token.startsWith("'") && token.endsWith("'")) {
    return { quote: "'", value: token.slice(1, -1) };
  }
  return { quote: null, value: token };
}

function isValidBinaryPath({ quote, value }) {
  if (value.length === 0 || value !== value.trim()) return false;
  if (value.startsWith("-") || ARCH_LIKE.has(value.toLowerCase())) return false;
  const path = quote === "'" ? value : value.replace(PATH_VAR, "x");
  return (quote ? QUOTED_BINARY_PATH : UNQUOTED_BINARY_PATH).test(path);
}

function isValidArch({ quote, value }) {
  return quote === "'" ? LITERAL_ARCHES.has(value) : VALID_ARCHES.has(value);
}

export function checkWorkflowLipoVerifyArch(yaml, file = ".github/workflows/release.yml") {
  const lines = yaml.split(/\r?\n/);
  let verified = 0;

  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (!trimmed || trimmed.startsWith("#") || !trimmed.includes("-verify_arch")) continue;

    const lineNumber = i + 1;
    const match = trimmed.match(LIPO_VERIFY_LINE);
    assert.ok(match, `${file}:${lineNumber}: invalid lipo -verify_arch command; ${CONVENTION_HINT}`);

    const binary = parseToken(match[1]);
    const arch = parseToken(match[2]);
    assert.ok(
      isValidBinaryPath(binary),
      `${file}:${lineNumber}: invalid binary path ${match[1]} before -verify_arch; ${CONVENTION_HINT}`,
    );
    assert.ok(
      isValidArch(arch),
      `${file}:${lineNumber}: invalid architecture ${match[2]} after -verify_arch; ${CONVENTION_HINT}`,
    );
    verified += 1;
  }

  assert.ok(verified > 0, `${file}: missing macOS lipo -verify_arch check; ${CONVENTION_HINT}`);
  return verified;
}
