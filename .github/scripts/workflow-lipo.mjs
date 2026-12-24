import assert from "node:assert/strict";

const LIPO_VERIFY_LINE = /^lipo\s+("[^"]+"|'[^']+'|\S+)\s+-verify_arch\s+("[^"]+"|'[^']+'|\S+)$/;
const VALID_ARCHES = new Set(["arm64", "arm64e", "x86_64", "x86_64h", "$arch", "${arch}"]);
const ARCH_LIKE = new Set([...VALID_ARCHES, "aarch64"]);
const CONVENTION_HINT =
  "expected single-line convention `lipo <binary> -verify_arch <arch>` (update checkWorkflowLipoVerifyArch if intentionally changed)";

function unquote(token) {
  if (
    token.length >= 2 &&
    ((token.startsWith('"') && token.endsWith('"')) || (token.startsWith("'") && token.endsWith("'")))
  ) {
    return token.slice(1, -1);
  }
  return token;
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

    const binary = unquote(match[1]);
    const arch = unquote(match[2]);
    assert.ok(
      binary.length > 0 && !binary.startsWith("-") && !ARCH_LIKE.has(binary.toLowerCase()),
      `${file}:${lineNumber}: invalid binary path ${match[1]} before -verify_arch; ${CONVENTION_HINT}`,
    );
    assert.ok(
      VALID_ARCHES.has(arch),
      `${file}:${lineNumber}: invalid architecture ${match[2]} after -verify_arch; ${CONVENTION_HINT}`,
    );
    verified += 1;
  }

  assert.ok(verified > 0, `${file}: missing macOS lipo -verify_arch check; ${CONVENTION_HINT}`);
  return verified;
}
