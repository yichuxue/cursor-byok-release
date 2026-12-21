import { expect, open, test, type App } from "nsh/test";

async function openModels(options: {
  locale?: string;
  storage?: Record<string, string>;
} = {}): Promise<App> {
  const { locale = "zh-CN", storage } = options;
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 960,
    height: 700,
    locale,
    clock: {},
    clipboard: "unchanged",
    storage,
  });
  await app.press("nav-models");
  return app;
}

test("deleting a model confirms, removes the model and empty parent channel, and reconciles default", async () => {
  const app = await openModels();

  expect(app.shows("channels-row-north")).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.shows("models-row-beta")).toBe(true);

  await app.press("models-delete-alpha");
  expect(app.shows("models-delete-dialog")).toBe(true);
  await app.press("models-delete-cancel");
  expect(app.shows("models-delete-dialog")).toBe(false);
  expect(app.shows("models-row-alpha")).toBe(true);

  await app.press("models-delete-alpha");
  await app.press("models-delete-confirm");
  expect(app.shows("models-delete-dialog")).toBe(false);
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.shows("channels-row-north")).toBe(false);
  expect(app.shows("models-default-beta")).toBe(true);
  expect(app.texts().join(" ")).toContain("已删除模型");
});

test("deleting a channel removes the channel and all its models with confirmation", async () => {
  const app = await openModels();

  await app.press("channels-delete-south");
  expect(app.shows("models-delete-dialog")).toBe(true);
  await app.press("models-delete-confirm");
  expect(app.shows("models-delete-dialog")).toBe(false);
  expect(app.shows("channels-row-south")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(false);
  expect(app.shows("channels-row-north")).toBe(true);
  expect(app.texts().join(" ")).toContain("已删除渠道");
});

test("failed channel deletion shows error toast inside the dialog and keeps channel intact", async () => {
  const app = await openModels({
    locale: "en-US",
    storage: { "fixture.deleteChannelError": "channel stale" },
  });

  await app.press("channels-delete-south");
  await app.press("models-delete-confirm");
  expect(app.shows("models-delete-dialog")).toBe(true);
  expect(app.shows("models-delete-dialog >> channel-delete-error")).toBe(true);
  expect(app.layout("models-delete-dialog >> channel-delete-error")).toMatchObject({ hidden: false, clipped: false });
  expect(app.shows("channels-row-south")).toBe(true);
  expect(app.texts().join(" ")).toContain("Channel changed");
});
