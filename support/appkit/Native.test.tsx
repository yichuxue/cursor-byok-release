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

test("AppKit native empty database opens channel setup from both entry points before storage checks", async () => {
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
  for (const entry of ["overview-setup-action", "settings-models"]) {
    if (entry === "settings-models") {
      await app.press("nav-settings");
      await revealSetting(app, entry);
    }
    expect(app.layout(entry)).toMatchObject({ hidden: false, clipped: false });
    await app.press(entry);
    await app.waitFor("channels-name");
    expect(app.value("channels-name")).toBe("");
    expect(app.layout("channels-close")).toMatchObject({ hidden: false, clipped: false });
    await app.press("channels-close");
    await app.waitFor("models-empty");
    expect(app.shows("channels-name")).toBe(false);
    expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  }
  await app.press("nav-calls");
  await app.waitFor("text:No requests yet");
  await app.press("nav-models");
  await app.waitFor("models-empty");
  await app.press("nav-settings");
  await revealSetting(app, "settings-records");
  expect(app.accessibility("settings-records")?.name).toBe("0 calls · 0 traces");
  await revealSetting(app, "storage-preview");
  expect(app.enabled("storage-preview")).toBe(true);
  await app.press("storage-preview");
  await revealSetting(app, "storage-preview-result");
  expect(app.texts()).toContain("0 matching calls · 0 matching traces");
  expect(app.shows("storage-blocked")).toBe(true);
  expect(app.shows("storage-prepare")).toBe(false);
  expect(app.shows("storage-confirm")).toBe(false);
  expect(app.shows("backups-open")).toBe(true);
  expect(app.shows("backups-refresh")).toBe(false);
  for (const action of ["backups-open", "backups-refresh"]) {
    await revealSetting(app, action);
    expect(app.enabled(action)).toBe(true);
    await app.press(action);
    await revealSetting(app, "backups-empty");
    expect(app.texts()).toContain("No matching upgrade backups found.");
    expect(app.shows("backups-status")).toBe(false);
    expect(app.shows("backups-entry-0")).toBe(false);
    expect(app.shows("backups-pagination")).toBe(false);
    expect(app.enabled("backups-refresh")).toBe(true);
  }
  await revealSetting(app, "backups-close");
  expect(app.enabled("backups-close")).toBe(true);
  await app.press("backups-close");
  await app.waitFor("backups-open");
  expect(app.shows("backups-empty")).toBe(false);
  expect(app.shows("storage-preview-result")).toBe(true);
  expect(app.accessibility("settings-records")?.name).toBe("0 calls · 0 traces");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.dialogs()).toEqual([]);
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  await app.window("main").pressClose();
  await app.waitUntil(() => app.windowIds().length === 0);
  expect(app.window("main").state()).toBeNull();
  expect(app.storage()["appkit.database"]).toBe("verified");
}, 45000);
