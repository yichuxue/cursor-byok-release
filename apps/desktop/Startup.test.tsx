import { expect, open, test, type App } from "nsh/test";

function desktop(storage: Record<string, string>, platform: "macos" | "windows" | "linux" = "macos") {
  return open("./src/fixtures/Desktop.tsx", { platform, width: 820, height: 558, locale: "en-US", clock: {}, storage });
}

function noReads(app: App) {
  for (const key of ["reads", "listeners", "overview", "callQuery", "tests", "diagnosticDialog", "storageQuery"]) {
    expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
}

test("closing and reopening preserves the last content size without restarting the gateway", async () => {
  for (const platform of ["macos", "windows", "linux"] as const) {
    const app = await desktop({}, platform);
    const checkSize = (width: number, height: number) => {
      expect(app.windowIds()).toEqual(["main"]);
      expect(app.window("main").state()).toMatchObject({ visible: true, contentBounds: { size: { width, height } } });
      expect(app.layout("desktop-header")).toMatchObject({ width, clipped: false });
      expect(app.layout("desktop-status")).toMatchObject({ width, clipped: false });
      expect(app.storage()).toMatchObject({ "fixture.starts": "1", "fixture.listeners": "1" });
    };
    checkSize(820, 558);
    for (const [width, height] of [[1040, 680], [820, 558]]) {
      await app.setViewport(width, height);
      checkSize(width, height);
      await app.window("main").pressClose();
      expect(app.windowIds()).toEqual([]);
      expect(app.storage()["fixture.listeners"]).toBe("0");
      await app.reopen();
      checkSize(width, height);
      await app.reopen();
      checkSize(width, height);
    }
    expect(app.storage()["fixture.shutdown"]).toBeUndefined();
  }
});

test("startup is shared across windows and blocks all gateway actions until it succeeds", async () => {
  const app = await desktop({ "fixture.slowStart": "yes" });
  expect(app.storage()["fixture.starts"]).toBe("1");
  expect(app.enabled("refresh")).toBe(false);
  expect(app.texts()).toContain("Starting gateway…");
  expect(app.shows("cursor-toggle")).toBe(false);
  await app.press("nav-models");
  expect(app.shows("models-add")).toBe(false);
  await app.press("nav-calls");
  expect(app.shows("calls-search")).toBe(false);
  await app.press("nav-settings");
  expect(app.shows("cursor-proxy-card")).toBe(false);
  expect(app.shows("external-card")).toBe(false);
  await app.window("main").pressClose();
  await app.reopen();
  noReads(app);
  await app.wait(800);
  expect(app.shows("overview-metrics")).toBe(true);
  expect(app.storage()["fixture.reads"]).toBe("1");
  expect(app.storage()["fixture.listeners"]).toBe("1");
  await app.press("refresh");
  await app.press("nav-settings");
  expect(app.shows("cursor-proxy-card")).toBe(true);
  expect(app.shows("external-card")).toBe(true);
  await app.window("main").pressClose();
  expect(app.storage()["fixture.listeners"]).toBe("0");
  await app.reopen();
  expect(app.storage()["fixture.starts"]).toBe("1");
  expect(app.storage()["fixture.reads"]).toBe("3");
});

test("startup finishing while hidden reads nothing until the window reopens", async () => {
  const app = await desktop({ "fixture.slowStart": "yes" });
  await app.window("main").pressClose();
  await app.wait(800);
  noReads(app);
  await app.reopen();
  expect(app.storage()["fixture.starts"]).toBe("1");
  expect(app.storage()["fixture.reads"]).toBe("1");
  expect(app.shows("cursor-toggle")).toBe(true);
});

test("repeated Windows and Linux wakeups preserve the active test and only one gateway subscription", async () => {
  for (const platform of ["windows", "linux"] as const) {
    const app = await desktop({ "fixture.slow": "yes" }, platform);
    await app.press("nav-models");
    await app.press("models-test-alpha");
    await app.window("main").pressClose();
    expect(app.windowIds()).toEqual([]);
    expect(app.storage()["fixture.listeners"]).toBe("0");
    expect(app.storage()["fixture.shutdown"]).toBeUndefined();
    await app.reopen();
    await app.press("nav-models");
    const reads = app.storage()["fixture.reads"];
    await app.reopen();
    expect(app.windowIds()).toEqual(["main"]);
    expect(app.window("main").state()?.visible).toBe(true);
    expect(app.storage()["fixture.reads"]).toBe(reads);
    expect(app.storage()["fixture.listeners"]).toBe("1");
    expect(app.storage()["fixture.starts"]).toBe("1");
    await app.press("models-stop-alpha");
    expect(app.shows("models-test-status-alpha >> text:Canceled")).toBe(true);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }
});

test("a wakeup while quitting cannot reopen a closed window or restart subscriptions", async () => {
  for (const platform of ["windows", "linux"] as const) {
    const app = await desktop({ "fixture.slowShutdown": "yes" }, platform);
    await app.window("main").pressClose();
    await app.quitRequest();
    await app.reopen();
    expect(app.windowIds()).toEqual([]);
    expect(app.storage()["fixture.listeners"]).toBe("0");
    expect(app.storage()["fixture.reads"]).toBe("1");
    expect(app.storage()["fixture.starts"]).toBe("1");
    await app.wait(1100);
    expect(app.quit()).toBe(true);
    expect(app.storage()["fixture.shutdown"]).toBe("done");
  }
});

test("a failed gateway start waits for explicit retry even after reopening", async () => {
  const app = await desktop({ "fixture.startupFailed": "yes", "fixture.slowStart": "yes" });
  await app.wait(800);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.texts().join(" ")).not.toContain("internal database details");
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.accessibility("refresh")?.name).toBe("Retry");
  expect(app.storage()["fixture.starts"]).toBe("1");
  noReads(app);
  await app.press("refresh");
  expect(app.enabled("refresh")).toBe(false);
  expect(app.storage()["fixture.starts"]).toBe("2");
  noReads(app);
  await app.wait(800);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.storage()["fixture.reads"]).toBe("1");
  expect(app.storage()["fixture.listeners"]).toBe("1");
});

test("retrying a snapshot and processing notifications never starts the gateway again", async () => {
  const app = await desktop({ "fixture.snapshotFailure": "yes", "fixture.live": "yes" });
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.texts().join(" ")).not.toContain("internal snapshot details");
  expect(app.storage()["fixture.reads"]).toBe("1");
  await app.press("refresh");
  await app.wait(1400);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Connected");
  expect(app.accessibility("cursor-editor-status")?.description).toContain("verified through the local proxy");
  expect(Number(app.storage()["fixture.reads"])).toBeGreaterThan(2);
  expect(app.storage()["fixture.starts"]).toBe("1");
});

test("a late gateway start cannot subscribe or read while quitting", async () => {
  const app = await desktop({ "fixture.slowStart": "yes", "fixture.slowShutdown": "yes" });
  await app.quitRequest();
  await app.wait(800);
  noReads(app);
  await app.wait(300);
  expect(app.quit()).toBe(true);
  expect(app.storage()["fixture.shutdown"]).toBe("done");
  expect(app.storage()["fixture.starts"]).toBe("1");
  noReads(app);
});
