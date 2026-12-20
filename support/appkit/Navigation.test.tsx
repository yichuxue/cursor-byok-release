import { expect, open, test } from "nsh/test";

const warmupRounds = 2;
const measuredRounds = 20;
const pages = [
  ["calls", "call-status-one"],
  ["models", "models-default-alpha"],
  ["settings", "cursor-proxy-card"],
  ["overview", "overview-metrics"],
] as const;

test("AppKit navigation from tab press to the frame after data layout", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", colorScheme: "light", network: {},
    storage: { "settings.language": "en-US", "settings.theme": "light" },
  });
  await app.waitFor("overview-metrics");
  expect(app.clock).toBe(null);
  expect(app.accessibility("nav-overview")).toMatchObject({ selected: true, name: "Overview" });
  const window = app.window("main");
  const scaleFactor = window.state()?.scaleFactor;
  expect(scaleFactor).toBeGreaterThan(0);
  const samples = [];
  let sequence = 0;
  for (let round = 0; round < warmupRounds + measuredRounds; round++) {
    for (const [page, selector] of pages) {
      const key = `fixture.navigation.${++sequence}`;
      expect(app.shows(selector)).toBe(false);
      expect(app.storage()[key]).toBe(undefined);
      await app.press(`nav-${page}`);
      await app.waitFor(selector);
      await app.waitUntil(() => !!app.storage()[key]);
      expect(window.state()).toMatchObject({
        visible: true, minimized: false, scaleFactor, contentBounds: { size: { width: 820, height: 558 } },
      });
      expect(app.accessibility(`nav-${page}`)?.selected).toBe(true);
      const layout = app.layout(selector);
      expect(layout).toMatchObject({ hidden: false, clipped: false });
      expect(layout?.width).toBeGreaterThan(0);
      expect(layout?.height).toBeGreaterThan(0);
      const sample = JSON.parse(app.storage()[key]);
      expect(sample.page).toBe(page);
      expect(Number.isFinite(sample.layoutMs) && sample.layoutMs > 0).toBe(true);
      expect(Number.isFinite(sample.frameMs) && sample.frameMs >= sample.layoutMs).toBe(true);
      if (round >= warmupRounds) samples.push(sample);
    }
  }
  expect(app.requests()).toEqual([]);
  expect(app.storage()["fixture.starts"]).toBe("1");
  expect(samples.length).toBe(measuredRounds * pages.length);
  console.log(`APPKIT_NAVIGATION=${JSON.stringify({ warmupRounds, measuredRounds, scaleFactor, samples })}`);
}, 120_000);
