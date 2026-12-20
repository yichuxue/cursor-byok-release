import { expect, open, test, type App } from "nsh/test";

async function revealSetting(app: App, id: string) {
  await app.waitFor(id);
  const viewport = app.layout("settings-scroll")!;
  expect(viewport).toMatchObject({ hidden: false, clipped: false });
  const before = app.layout(id)!;
  const top = before.y - viewport.y;
  const bottom = top + before.height - viewport.height;
  if (top < 0 || bottom > 0) await app.scroll("settings-scroll", Math.floor(top));
  const control = app.layout(id)!;
  expect(control).toMatchObject({ hidden: false, clipped: false });
  expect(control.width).toBeGreaterThan(0);
  expect(control.height).toBeGreaterThan(0);
  expect(control.y).toBeGreaterThanOrEqual(viewport.y);
  expect(control.y + control.height).toBeLessThanOrEqual(viewport.y + viewport.height);
}

test("AppKit native empty database opens channel setup from overview into Models before settings checks", async () => {
  const app = await open("./DesktopEntry.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", storage: { "settings.language": "en-US" }, network: {},
  });
  await app.waitUntil(() => app.shows("isolation-blocked") || app.shows("desktop-error") || app.shows("overview-add-model"), { timeout: 15000 });
  expect(app.shows("isolation-blocked")).toBe(false);
  expect(app.shows("desktop-error")).toBe(false);
  await app.waitUntil(() => !!app.storage()["appkit.database"], { timeout: 12000 });
  expect(app.storage()["appkit.database"]).toBe("verified");
  expect(app.storage()["fixture.starts"]).toBeUndefined();
  expect(app.windowIds()).toEqual(["main"]);
  expect(app.window("main").state()).toMatchObject({
    visible: true, minimized: false, contentBounds: { size: { width: 820, height: 558 } },
  });
  await app.waitFor("overview-setup");
  expect(app.shows("overview-add-model")).toBe(true);
  expect(app.shows("status-database")).toBe(true);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  if (app.shows("cursor-editor-status")) {
    expect(app.layout("cursor-editor-status")).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.layout("overview-setup-action")).toMatchObject({ hidden: false, clipped: false });
  await app.press("overview-setup-action");
  await app.waitFor("channels-name");
  expect(app.value("channels-name")).toBe("");
  expect(app.layout("channels-close")).toMatchObject({ hidden: false, clipped: false });
  await app.press("channels-close");
  await app.waitFor("models-empty");
  expect(app.shows("channels-name")).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  await app.press("nav-calls");
  await app.waitFor("text:No requests yet");
  await app.press("nav-models");
  await app.waitFor("models-empty");
  await app.press("nav-settings");
  await revealSetting(app, "cursor-proxy-card");
  expect(app.accessibility("cursor-ca-state")?.name).toBe("CA missing");
  await revealSetting(app, "external-card");
  expect(app.accessibility("external-state")?.name).toBe("Off");
  await revealSetting(app, "global-pricing-panel");
  expect(app.enabled("global-pricing-open")).toBe(true);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.dialogs()).toEqual([]);
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  await app.window("main").pressClose();
  await app.waitUntil(() => app.windowIds().length === 0);
  expect(app.window("main").state()).toBeNull();
  expect(app.storage()["appkit.database"]).toBe("verified");
}, 45000);
