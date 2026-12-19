import { expect, open, test } from "nsh/test";

const options = {
  platform: "macos", width: 820, height: 558, locale: "en-US", storage: {}, network: {},
} as const;

test("AppKit preflight rejects another app ID before entry", async () => {
  const app = await open("./WrongId.tsx", options);
  await app.waitFor("isolation-blocked");
  expect(app.texts()).toContain("AppKit isolation requires the temporary app ID");
  expect(app.shows("isolated-entry")).toBe(false);
});

test("AppKit preflight rejects another data directory before entry", async () => {
  const app = await open("./WrongDirectory.tsx", options);
  await app.waitFor("isolation-blocked");
  expect(app.texts()).toContain("AppKit data directory must be a direct child of the private temporary directory");
  expect(app.shows("isolated-entry")).toBe(false);
});

test("AppKit preflight checks the temporary app ID and data directory before entry", async () => {
  const app = await open("./NativeEntry.tsx", options);
  await app.waitFor("isolated-entry");
  expect(app.windowIds()).toEqual(["main"]);
  expect(app.window("main").state()).toMatchObject({
    visible: true, minimized: false, contentBounds: { size: { width: 820, height: 558 } },
  });
  expect(app.storage()).toEqual({});
  expect(app.requests()).toEqual([]);
});
