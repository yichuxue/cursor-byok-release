import { expect, open, test, type App } from "nsh/test";

function desktop(storage?: Record<string, string>) {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {}, storage,
  });
}

function reads(app: App) {
  return Number(app.storage()["fixture.overviewReads"]);
}

function requestId(app: App): string {
  const { requestId } = JSON.parse(app.storage()["fixture.overview"]);
  expect(typeof requestId).toBe("string");
  expect(/^[1-9]\d*$/.test(requestId)).toBe(true);
  return requestId;
}

function cancellations(app: App): string[] {
  return JSON.parse(app.storage()["fixture.overviewCancels"] ?? "[]");
}

test("a pending preset never borrows the previous overview range for a custom draft", async () => {
  const app = await desktop({ "fixture.slowUsage": "yes" });
  await app.press("range-tenMinutes");
  expect(app.shows("overview-metrics")).toBe(false);
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-apply");
  await app.wait(600);
  await app.press("overview-view-calls");
  const { startMs, endMs, modelIds } = JSON.parse(app.storage()["fixture.callQuery"]).scope;
  expect(endMs - startMs).toBe(600_000);
  expect(modelIds).toEqual(["alpha"]);
});

test("hour to ten minutes to hour cancels only the two superseded reads", async () => {
  const app = await desktop({ "fixture.slowUsage": "yes" });
  await app.press("range-hour");
  const first = requestId(app);
  await app.wait(200);
  await app.press("range-tenMinutes");
  const second = requestId(app);
  expect(Number(second)).toBeGreaterThan(Number(first));
  expect(cancellations(app)).toEqual([first]);
  await app.press("range-hour");
  const latest = requestId(app);
  expect(Number(latest)).toBeGreaterThan(Number(second));
  expect(cancellations(app)).toEqual([first, second]);
  await app.wait(350);
  expect(app.shows("overview-metrics")).toBe(false);
  expect(app.shows("overview-retry")).toBe(false);
  await app.wait(250);
  expect(app.shows("overview-metrics")).toBe(true);
  await app.press("overview-view-calls");
  const { startMs, endMs } = JSON.parse(app.storage()["fixture.callQuery"]).scope;
  expect(endMs - startMs).toBe(3_600_000);
  expect(cancellations(app)).toEqual([first, second]);
});

test("leaving overview and closing its window cancel separate reads and reopening gets a new ID", async () => {
  const app = await desktop({ "fixture.slowUsage": "yes" });
  await app.press("range-hour");
  const first = requestId(app);
  await app.press("nav-calls");
  expect(cancellations(app)).toEqual([first]);
  await app.press("nav-overview");
  const second = requestId(app);
  expect(Number(second)).toBeGreaterThan(Number(first));
  await app.window("main").pressClose();
  expect(cancellations(app)).toEqual([first, second]);
  await app.reopen();
  expect(Number(requestId(app))).toBeGreaterThan(Number(second));
  await app.wait(600);
  expect(app.shows("overview-metrics")).toBe(true);
  expect(app.shows("overview-retry")).toBe(false);
  await app.window("main").pressClose();
  expect(cancellations(app)).toEqual([first, second]);
  expect(app.storage()["fixture.starts"]).toBe("1");
});

test("a rejected overview cancellation cannot replace the new range with a late response", async () => {
  const app = await desktop({ "fixture.slowUsage": "yes", "fixture.overviewCancelFailure": "yes" });
  await app.press("range-hour");
  const obsolete = requestId(app);
  await app.press("range-week");
  expect(cancellations(app)).toEqual([obsolete]);
  await app.wait(600);
  expect(app.shows("overview-retry")).toBe(false);
  await app.press("overview-view-calls");
  const { startMs, endMs } = JSON.parse(app.storage()["fixture.callQuery"]).scope;
  expect(endMs - startMs).toBe(7 * 86_400_000);
  expect(cancellations(app)).toEqual([obsolete]);
});

test("quitting cancels the active overview once without showing a failure during shutdown", async () => {
  const app = await desktop({ "fixture.slowUsage": "yes", "fixture.slowShutdown": "yes" });
  await app.press("range-hour");
  const active = requestId(app);
  await app.quitRequest();
  expect(app.quit()).toBe(false);
  expect(cancellations(app)).toEqual([active]);
  await app.wait(600);
  expect(app.shows("overview-retry")).toBe(false);
  expect(reads(app)).toBe(2);
  await app.wait(500);
  expect(app.quit()).toBe(true);
  expect(cancellations(app)).toEqual([active]);
});

test("quitting discards a scheduled overview refresh while shutdown is pending", async () => {
  const app = await desktop({ "fixture.slowShutdown": "yes" });
  await app.host.send("notifyChange");
  expect(app.storage()["fixture.reads"]).toBe("2");
  await app.quitRequest();
  await app.wait(300);
  expect(app.quit()).toBe(false);
  expect(reads(app)).toBe(1);
  expect(app.shows("overview-metrics")).toBe(true);
  expect(cancellations(app)).toEqual([]);
  await app.wait(800);
  expect(app.quit()).toBe(true);
  expect(reads(app)).toBe(1);
});

test("overview batches continuous notifications without postponing the first scheduled read", async () => {
  const app = await desktop();
  expect(reads(app)).toBe(1);
  for (let step = 0; step < 6; step++) {
    await app.host.send("notifyChange");
    await app.wait(100);
    expect(reads(app)).toBe(1 + Math.floor((step + 1) / 3));
  }
  expect(app.storage()["fixture.reads"]).toBe("7");
  await app.wait(1000);
  expect(reads(app)).toBe(3);
  expect(cancellations(app)).toEqual([]);
});

test("Cursor process changes leave the current overview read intact and manual refresh still reloads it", async () => {
  const app = await desktop({ "fixture.observed": "editor", "fixture.cursorAppState": "running", "fixture.slowUsage": "yes" });
  expect(app.accessibility("cursor-app-status")?.name).toBe("Cursor is running");
  expect(app.storage()["fixture.reads"]).toBe("1");
  expect(reads(app)).toBe(1);
  await app.press("range-hour");
  const active = requestId(app);
  await app.host.send("cursorAppChanged", "multiple");
  expect(app.accessibility("cursor-app-status")?.name).toBe("Multiple Cursor instances");
  expect(app.shows("overview-metrics")).toBe(false);
  await app.wait(900);
  expect(app.shows("overview-metrics")).toBe(true);
  expect(requestId(app)).toBe(active);
  expect(app.storage()["fixture.reads"]).toBe("1");
  expect(reads(app)).toBe(2);
  expect(cancellations(app)).toEqual([]);
  await app.press("refresh");
  await app.wait(900);
  expect(app.storage()["fixture.reads"]).toBe("2");
  expect(reads(app)).toBe(3);
  expect(Number(requestId(app))).toBeGreaterThan(Number(active));
  expect(app.accessibility("cursor-app-status")?.name).toBe("Multiple Cursor instances");
  expect(cancellations(app)).toEqual([]);
});

test("reopening receives the latest Cursor state and process changes leave the request log alone", async () => {
  const app = await desktop({ "fixture.observed": "editor", "fixture.cursorAppState": "running" });
  await app.window("main").pressClose();
  await app.host.send("cursorAppChanged", "multiple");
  await app.wait(300);
  expect(app.storage()).toMatchObject({ "fixture.listeners": "0", "fixture.reads": "1" });
  expect(reads(app)).toBe(1);
  await app.reopen();
  expect(app.storage()).toMatchObject({ "fixture.starts": "1", "fixture.listeners": "1", "fixture.reads": "2" });
  expect(app.accessibility("cursor-app-status")?.name).toBe("Multiple Cursor instances");
  expect(reads(app)).toBe(2);
  await app.press("nav-calls");
  const previous = Number(app.storage()["fixture.callReads"]);
  expect(previous).toBeGreaterThan(0);
  await app.host.send("cursorAppChanged", "running");
  expect(app.accessibility("cursor-app-status")?.name).toBe("Cursor is running");
  await app.wait(300);
  expect(app.storage()["fixture.reads"]).toBe("2");
  expect(Number(app.storage()["fixture.callReads"])).toBe(previous);
  expect(reads(app)).toBe(2);
  expect(cancellations(app)).toEqual([]);
});

test("overview refreshes a changed outcome at the same row count without delaying the editor status", async () => {
  const app = await desktop({ "fixture.live": "yes", "fixture.cursorAppState": "running" });
  expect(app.texts()).toContain("1 succeeded / 1 failed");
  await app.wait(600);
  expect(app.storage()["fixture.reads"]).toBe("2");
  await app.host.send("cursorAppChanged", "multiple");
  expect(app.accessibility("cursor-app-status")?.name).toBe("Multiple Cursor instances");
  expect(app.storage()["fixture.reads"]).toBe("2");
  await app.wait(600);
  expect(app.accessibility("cursor-editor-status")?.description).toContain("verified through the local proxy");
  expect(app.accessibility("cursor-app-status")?.name).toBe("Multiple Cursor instances");
  expect(app.storage()["fixture.reads"]).toBe("3");
  expect(reads(app)).toBe(1);
  await app.wait(200);
  expect(app.texts()).toContain("2 succeeded / 1 failed");
  expect(reads(app)).toBe(2);
  expect(cancellations(app)).toEqual([]);
});

test("overview takes a new range immediately and reads once more for changes during a slow load", async () => {
  const app = await desktop({ "fixture.slowUsage": "yes" });
  await app.host.send("notifyChange");
  await app.press("range-hour");
  expect(reads(app)).toBe(2);
  await app.host.send("notifyChange");
  await app.wait(300);
  await app.host.send("notifyChange");
  await app.wait(300);
  expect(app.shows("overview-metrics")).toBe(true);
  expect(reads(app)).toBe(2);
  await app.wait(200);
  expect(reads(app)).toBe(3);
  expect(app.shows("overview-metrics")).toBe(true);
  await app.wait(1000);
  expect(reads(app)).toBe(3);
});

test("overview retry replaces a scheduled refresh immediately", async () => {
  const app = await desktop({ "fixture.usageFailure": "yes" });
  await app.host.send("notifyChange");
  await app.press("overview-retry");
  expect(reads(app)).toBe(2);
  await app.wait(500);
  expect(reads(app)).toBe(2);
  expect(app.shows("overview-retry")).toBe(true);
  await app.press("nav-models");
  expect(cancellations(app)).toEqual([]);
});

test("leaving overview drops scheduled reads on other pages and while the window is closed", async () => {
  const app = await desktop();
  await app.host.send("notifyChange");
  for (const page of ["calls", "models", "settings"]) {
    await app.press(`nav-${page}`);
    await app.host.send("notifyChange");
    await app.wait(300);
    expect(reads(app)).toBe(1);
  }
  await app.press("nav-overview");
  expect(reads(app)).toBe(2);
  await app.host.send("notifyChange");
  await app.window("main").pressClose();
  await app.wait(300);
  expect(reads(app)).toBe(2);
});
