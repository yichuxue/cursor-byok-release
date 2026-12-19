import { expect, open, test, type App } from "nsh/test";
import { supplier } from "./Supplier";

function visible(app: App, ...ids: string[]) {
  for (const id of ids) {
    const frame = app.layout(id);
    expect(frame).toMatchObject({ hidden: false, clipped: false });
    expect(frame?.width).toBeGreaterThan(0);
    expect(frame?.height).toBeGreaterThan(0);
  }
}

function checkCursorOff(app: App) {
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  if (app.shows("cursor-editor-status")) {
    expect(app.layout("cursor-editor-status")).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.shows("status-model >> text:Not set")).toBe(true);
}

async function preview(app: App) {
  await app.press("nav-overview");
  await app.waitFor("text:Review model test");
  visible(app, "overview-setup-action");
  await app.press("overview-setup-action");
  await app.waitFor("models-send");
  visible(app, "test-kind-text", "test-recipient", "test-confirmation", "models-cancel-test", "models-send");
  expect(app.accessibility("test-kind-text")?.checked).toBe("true");
  expect(app.accessibility("test-recipient")?.name).toBe(`${supplier} · Local`);
  expect(app.accessibility("test-confirmation")?.name).toContain("fixed text prompt");
  expect(app.enabled("models-send")).toBe(true);
}

async function cancelPreview() {
  expect(/^http:\/\/127\.0\.0\.1:\d+$/.test(supplier)).toBe(true);
  const app = await open("./DesktopEntry.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", storage: { "settings.language": "en-US" }, network: {},
  });
  await app.waitUntil(() => app.shows("isolation-blocked") || app.shows("desktop-error") || app.shows("overview-add-model"), { timeout: 15000 });
  expect(app.shows("isolation-blocked")).toBe(false);
  expect(app.shows("desktop-error")).toBe(false);
  await app.waitUntil(() => !!app.storage()["appkit.database"], { timeout: 12000 });
  expect(app.storage()["appkit.database"]).toBe("verified");
  expect(app.storage()["fixture.starts"]).toBeUndefined();
  expect(app.window("main").state()).toMatchObject({ visible: true, contentBounds: { size: { width: 820, height: 558 } } });
  await app.waitFor("text:Add your first model");
  visible(app, "overview-setup-action", "status-database");
  checkCursorOff(app);
  await app.press("overview-setup-action");
  await app.waitFor("channels-name");
  visible(app, "channels-name", "models-url", "models-api-key", "channels-fetch", "models-save");
  await app.type("channels-name", "Local");
  await app.type("models-url", supplier);
  await app.type("models-api-key", "fixture-only");
  expect(app.shows("channels-model-local-chat")).toBe(false);
  await app.press("channels-fetch");
  await app.waitFor("channels-model-local-chat");
  visible(app, "channels-model-local-chat");
  expect(app.accessibility("channels-model-local-chat")?.checked).toBe("false");
  await app.press("channels-model-local-chat");
  expect(app.accessibility("channels-model-local-chat")?.checked).toBe("true");
  await app.press("models-save");
  await app.waitFor("channels-name", { state: "gone" });
  await app.waitFor("setup-choose");
  visible(app, "setup-choose");
  expect(app.shows("channels-backdrop")).toBe(false);
  checkCursorOff(app);

  await preview(app);
  await app.press("models-cancel-test");
  await app.waitFor("models-send", { state: "gone" });
  expect(app.shows("test-status")).toBe(false);
  return app;
}

test("AppKit native cancel leaves history empty and makes no inference request", async () => {
  const app = await cancelPreview();
  await app.press("nav-calls");
  await app.waitFor("text:No requests yet");
  checkCursorOff(app);
  await app.window("main").pressClose();
  await app.waitUntil(() => app.windowIds().length === 0);
}, 60000);

test("AppKit native model setup confirms one text test with Cursor off", async () => {
  const app = await cancelPreview();
  await preview(app);
  await app.press("models-send");
  await app.waitFor("text:Test passed", { timeout: 15000 });
  visible(app, "setup-next");
  checkCursorOff(app);

  const host = supplier.slice("http://".length);
  await app.press("nav-calls");
  const row = `label:local-chat · ${host} · Completed. View call details`;
  await app.waitFor(row);
  expect(app.texts()).toContain("1–1 of 1");
  await app.press(row);
  await app.waitFor("call-total-tokens");
  expect(app.accessibility("call-total-tokens")?.name).toBe("23");
  expect(app.accessibility("call-destination")?.name).toBe(host);
  await app.press("call-tab-usage");
  await app.waitFor("call-usage-reported-input");
  expect(app.accessibility("call-usage-reported-input")?.name).toBe("18");
  expect(app.accessibility("call-usage-cache-read")?.name).toBe("4");
  expect(app.accessibility("call-usage-output")?.name).toBe("5");
  await app.press("call-details-close");
  await app.waitFor("call-details-dialog", { state: "gone" });
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.dialogs()).toEqual([]);
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  await app.window("main").pressClose();
  await app.waitUntil(() => app.windowIds().length === 0);
}, 60000);
