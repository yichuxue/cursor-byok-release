import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const theme = new URL("../../apps/desktop/theme.json", import.meta.url);
const { cssVars } = JSON.parse(readFileSync(theme, "utf8"));

function rgb(hex) {
  assert.match(hex, /^#[\da-f]{6}$/i);
  return [...Buffer.from(hex.slice(1), "hex")];
}

function composite(color, surface, opacity) {
  return color.map((channel, index) => channel * opacity + surface[index] * (1 - opacity));
}

function luminance(color) {
  const [red, green, blue] = color.map(channel => {
    const value = channel / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

function contrast(first, second) {
  const brighter = Math.max(first, second);
  const darker = Math.min(first, second);
  return (brighter + 0.05) / (darker + 0.05);
}

for (const mode of ["light", "dark"]) {
  for (const surfaceName of ["card", "background"]) {
    for (const [state, opacity] of [["normal", 1], ["hover:opacity-90", 0.9]]) {
      test(`${mode} action on ${surfaceName} meets WCAG contrast in ${state}`, () => {
        const colors = cssVars[mode];
        const surface = rgb(colors[surfaceName]);
        const label = luminance(composite(rgb(colors["primary-foreground"]), surface, opacity));
        const button = luminance(composite(rgb(colors.action), surface, opacity));
        const textRatio = contrast(label, button);
        const boundaryRatio = contrast(button, luminance(surface));
        assert.ok(textRatio >= 4.5, `label contrast ${textRatio.toFixed(3)}:1 below 4.5:1`);
        assert.ok(boundaryRatio >= 3, `button contrast ${boundaryRatio.toFixed(3)}:1 below 3:1`);
      });
    }
  }
}

test("primary action keeps white text and a visible focus ring", () => {
  assert.equal(cssVars.theme.ring, "var(--primary)");
  for (const mode of ["light", "dark"]) {
    const colors = cssVars[mode];
    assert.equal(colors["primary-foreground"], "#ffffff");
    const ring = luminance(rgb(colors.primary));
    for (const surface of ["card", "background"]) {
      const ratio = contrast(ring, luminance(rgb(colors[surface])));
      assert.ok(ratio >= 3, `${mode} focus ring on ${surface}: ${ratio.toFixed(3)}:1 below 3:1`);
    }
  }
});
