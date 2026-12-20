import { expect, open, test, type App } from "nsh/test";
import { supplier } from "./Supplier";

const durationPattern = /^\d+ms$|^\d+(?:\.\d)?s$/;

function visible(app: App, ...ids: string[]) {
  for (const id of ids) {
    const frame = app.layout(id);
    expect(frame).toMatchObject({ hidden: false, clipped: false });
    expect(frame?.width).toBeGreaterThan(0);
    expect(frame?.height).toBeGreaterThan(0);
  }
}

function checkCursorOff(app: App, model = "Not set") {
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  if (app.shows("cursor-editor-status")) {
    expect(app.layout("cursor-editor-status")).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.shows(`status-model >> text:${model}`)).toBe(true);
}

async function setupChannel() {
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
  checkCursorOff(app, "Not set");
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
  checkCursorOff(app, "local-chat");

  await app.press("nav-overview");
  await app.waitFor("text:Test models");
  visible(app, "overview-setup-action");
  await app.press("overview-setup-action");
  await app.waitFor("label:Test local-chat");
  visible(app, "label:Test local-chat");
  expect(app.enabled("label:Test local-chat")).toBe(true);
  expect(app.shows("model-test-dialog")).toBe(false);
  return app;
}

test("AppKit native cancel leaves history empty and makes no inference request", async () => {
  const app = await setupChannel();
  await app.press("nav-calls");
  await app.waitFor("text:No requests yet");
  checkCursorOff(app, "local-chat");
  await app.window("main").pressClose();
  await app.waitUntil(() => app.windowIds().length === 0);
}, 60000);

test("AppKit native model setup runs one inline text test with Cursor off", async () => {
  const app = await setupChannel();
  await app.press("label:Test local-chat");
  await app.waitUntil(() => {
    const label = app.texts().find(text => durationPattern.test(text));
    return !!label && app.accessibility(`label:${label}`)?.role === "button";
  }, { timeout: 15000 });
  const duration = app.texts().find(text => durationPattern.test(text))!;
  visible(app, `label:${duration}`);
  await app.press(`label:${duration}`);
  await app.waitFor("id:model-test-status");
  visible(app, "model-test-dialog", "model-test-title", "model-test-status", "model-test-id", "request-call-history", "model-test-close");
  expect(app.accessibility("model-test-title")?.name).toBe("Model test details");
  expect(app.accessibility("model-test-status")?.name).toBe("Test passed");
  await app.press("model-test-close");
  await app.waitFor("id:model-test-dialog", { state: "gone" });
  checkCursorOff(app, "local-chat");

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
