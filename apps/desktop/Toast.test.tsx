import { expect, open, test } from "nsh/test";

function desktop(storage?: Record<string, string>, locale = "zh-CN") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, storage,
  });
}

test("error toasts float at top-center as circular pills with status icon and enter/exit motion", async () => {
  const app = await desktop({ "fixture.testError": "credentials unavailable" });
  await app.press("nav-models");
  const tableBefore = app.layout("channels-table")!;
  await app.press("models-test-alpha");
  expect(app.shows("toast-viewport")).toBe(true);
  expect(app.shows("toast-icon-desktop-error")).toBe(true);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.layout("desktop-error")).toMatchObject({ hidden: false, clipped: false });
  // Top-center alignment: single-line compact pill centered near top, well clear of toolbar buttons.
  const toastBounds = app.layout("toast-desktop-error")!;
  const batchBounds = app.layout("models-batch-test")!;
  expect(toastBounds.y).toBeGreaterThanOrEqual(52);
  expect(toastBounds.y).toBeLessThan(90);
  expect(toastBounds.height).toBeLessThanOrEqual(36);
  expect(toastBounds.x + toastBounds.width).toBeLessThan(batchBounds.x);
  expect(Math.abs(toastBounds.x + toastBounds.width / 2 - 410)).toBeLessThanOrEqual(8);
  // Floating toast never inserts a row or shifts the channels table downward.
  expect(app.layout("channels-table")!.y).toBe(tableBefore.y);

  // Manual dismissal plays the exit animation before unmounting.
  await app.press("toast-dismiss-desktop-error");
  expect(app.shows("desktop-error")).toBe(true);
  await app.wait(260);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.shows("toast-viewport")).toBe(false);

  // Auto-dismiss hides transient error toasts after timeout while pausing when hidden.
  const timed = await desktop({ "fixture.cursorFailure": "yes" });
  await timed.press("cursor-toggle");
  await timed.wait(1100);
  expect(timed.shows("desktop-error")).toBe(true);
  await timed.window("main").pressClose();
  await timed.wait(6000);
  await timed.reopen();
  expect(timed.shows("desktop-error")).toBe(true);
  await timed.wait(5600);
  expect(timed.shows("desktop-error")).toBe(false);
});

test("dialog validation and save failures render as floating toasts without shifting dialog controls", async () => {
  const app = await desktop({ "fixture.saveError": "credentials unavailable" });
  await app.press("nav-models");
  await app.press("models-add");
  const saveBefore = app.layout("models-save")!;
  await app.press("models-save");
  expect(app.shows("models-error")).toBe(true);
  expect(app.layout("models-error")).toMatchObject({ hidden: false, clipped: false });
  expect(app.layout("models-save")!.y).toBe(saveBefore.y);
  expect(app.layout("models-save")).toMatchObject({ hidden: false, clipped: false });
  await app.press("models-cancel");
  expect(app.shows("models-error")).toBe(false);
  expect(app.shows("toast-viewport")).toBe(false);
});

test("saving a channel shows a Cursor reload toast only when Cursor takeover is active", async () => {
  const inactive = await desktop();
  await inactive.press("nav-models");
  await inactive.press("channels-edit-south");
  await inactive.press("models-save");
  expect(inactive.shows("channel-saved-toast")).toBe(false);

  const active = await desktop();
  await active.press("cursor-toggle");
  await active.press("nav-models");
  await active.press("channels-edit-south");
  await active.press("models-save");
  expect(active.shows("channel-saved-toast")).toBe(true);
  expect(active.accessibility("channel-saved-toast")?.name).toContain("Models");
  expect(active.layout("toast-channel-saved")!.height).toBeLessThanOrEqual(36);
});

test("persistent toasts default to non-dismissible", async () => {
  const startup = await desktop({ "fixture.startError": "credentials unavailable" });
  expect(startup.shows("desktop-error")).toBe(true);
  expect(startup.shows("toast-dismiss-desktop-error")).toBe(false);

  const stale = await desktop();
  await stale.press("nav-models");
  await stale.press("channels-edit-south");
  await stale.host.send("changeChannel", { id: "south" });
  expect(stale.shows("channels-save-error")).toBe(true);
  expect(stale.shows("toast-dismiss-channels-form")).toBe(false);
});

test("switching toast hosts resets hover so timed toasts resume auto-dismissing", async () => {
  const app = await desktop({ "fixture.cursorFailure": "yes" });
  await app.press("cursor-toggle");
  await app.wait(1100);
  expect(app.shows("desktop-error")).toBe(true);
  await app.press("nav-models");
  await app.press("channels-edit-south");
  await app.hover("toast-desktop-error");
  await app.wait(6000);
  expect(app.shows("desktop-error")).toBe(true);
  await app.keyboard.press("escape");
  expect(app.shows("role:dialog")).toBe(false);
  expect(app.shows("desktop-error")).toBe(true);
  await app.wait(5600);
  expect(app.shows("desktop-error")).toBe(false);
});

test("hidden window stops ticking setInterval for present timed toasts and resumes when shown", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {},
    storage: { "fixture.cursorFailure": "yes" },
    host: { params: { trackIntervals: true } },
  });
  await app.press("cursor-toggle");
  await app.wait(1100);
  expect(app.shows("desktop-error")).toBe(true);
  await app.wait(300);
  expect(Number(app.storage()["fixture.activeIntervals"])).toBeGreaterThan(0);

  await app.window("main").pressClose();
  expect(app.storage()["fixture.activeIntervals"]).toBe("0");
  const ticksBefore = Number(app.storage()["fixture.intervalTicks"]);
  await app.wait(6000);
  expect(Number(app.storage()["fixture.intervalTicks"])).toBe(ticksBefore);

  await app.reopen();
  expect(app.shows("desktop-error")).toBe(true);
  expect(Number(app.storage()["fixture.activeIntervals"])).toBeGreaterThan(0);
  await app.wait(5600);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.storage()["fixture.activeIntervals"]).toBe("0");
});

test("re-showing a dismissing toast keeps the new payload alive and runs its action callback", async () => {
  const app = await desktop({ "fixture.exportFailure": "yes", "fixture.slowExport": "yes" });
  await app.press("nav-calls");
  await app.press("calls-export");
  expect(app.shows("calls-export-status")).toBe(true);
  expect(app.accessibility("calls-export-status")?.name).toContain("导出失败");
  expect(app.shows("calls-export-dismiss")).toBe(true);
  expect(app.shows("calls-export-cancel")).toBe(false);

  // Start the exit animation on the failed toast, then immediately re-show the same id as a running export.
  await app.press("calls-export-dismiss");
  expect(app.shows("calls-export-status")).toBe(true);
  await app.press("calls-export");
  expect(app.accessibility("calls-export-status")?.name).toContain("正在选择保存位置或导出");
  expect(app.shows("calls-export-cancel")).toBe(true);
  expect(app.shows("calls-export-dismiss")).toBe(false);

  // Finishing the old toast's exit animation cannot clear the newer version or block its action callback.
  await app.wait(300);
  expect(app.shows("calls-export-status")).toBe(true);
  expect(app.accessibility("calls-export-status")?.name).toContain("正在选择保存位置或导出");
  expect(app.shows("calls-export-cancel")).toBe(true);
  expect(app.shows("calls-export-dismiss")).toBe(false);

  await app.press("calls-export-cancel");
  expect(app.storage()["fixture.cancelExport"]).toBe("done");
  expect(app.accessibility("calls-export-status")?.name).toContain("已取消导出");
  expect(app.shows("calls-export-cancel")).toBe(false);
  expect(app.shows("calls-export-dismiss")).toBe(true);

  // Replacing the persistent running toast with a timed cancelled toast restores auto-dismiss.
  await app.hover("nav-calls");
  await app.wait(5600);
  expect(app.shows("calls-export-status")).toBe(false);
  expect(app.shows("toast-viewport")).toBe(false);
});

test("replacing an exiting timed toast with a persistent action toast keeps the new payload and retry action", async () => {
  const app = await desktop({
    "fixture.observed": "editor",
    "fixture.testError": "credentials unavailable",
    "fixture.disableFailure": "yes",
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.accessibility("desktop-error")?.name).toContain("凭据不可用");
  expect(app.shows("toast-dismiss-desktop-error")).toBe(true);
  expect(app.shows("cursor-retry-disable")).toBe(false);

  // Dismiss the transient credential error, then replace the same id with a persistent disable failure during exit.
  await app.press("toast-dismiss-desktop-error");
  expect(app.shows("desktop-error")).toBe(true);
  await app.press("cursor-toggle");
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.accessibility("desktop-error")?.name).toContain("未能保存关闭设置");
  expect(app.shows("toast-dismiss-desktop-error")).toBe(false);
  expect(app.shows("cursor-retry-disable")).toBe(true);

  // Neither the old exit animation nor the old 5s timeout can clear the persistent replacement.
  await app.wait(5600);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.shows("cursor-retry-disable")).toBe(true);

  // The re-shown toast's action callback retries disabling and clears the error once it succeeds.
  await app.press("cursor-retry-disable");
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false, false]);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.shows("cursor-retry-disable")).toBe(false);
  expect(app.shows("toast-viewport")).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
});
