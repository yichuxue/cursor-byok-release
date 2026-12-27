import { expect, open, test, type App } from "nsh/test";

function desktop(platform: "macos" | "linux" | "windows", locale = "en-US", colorScheme: "light" | "dark" = "light", storage = {}) {
  return open("./src/fixtures/Desktop.tsx", {
    platform, locale, colorScheme, width: 820, height: 558, clock: {}, storage, network: {}, clipboard: "unchanged",
  });
}

function checkOffline(app: App, storage: Record<string, string>) {
  expect(app.storage()).toEqual(storage);
  expect(app.clipboard()).toBe("unchanged");
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  expect(app.dialogs()).toEqual([]);
}

test("the offline guide explains real Cursor proxy integration in both themes and both languages", async () => {
  for (const { locale, title, close, proxyHint, step2Hint, step3Hint } of [
    {
      locale: "zh-CN", title: "使用教程", close: "关闭",
      proxyHint: "127.0.0.1", step2Hint: "系统设置", step3Hint: "调用明细",
    },
    {
      locale: "en-US", title: "User guide", close: "Close",
      proxyHint: "127.0.0.1", step2Hint: "System settings", step3Hint: "Request log",
    },
  ]) {
    for (const scheme of ["light", "dark"] as const) {
      const app = await desktop("macos", locale, scheme);
      const storage = app.storage();
      expect(app.accessibility("status-help")).toMatchObject({ role: "button", name: title });
      await app.press("status-help");
      expect(app.accessibility("guide-title")?.name).toBe(title);
      expect(app.accessibility("guide-close")?.name).toBe(close);
      expect(app.accessibility("guide-connection")?.name).toContain(proxyHint);
      for (const selector of ["guide-dialog", "guide-title", "guide-connection", "guide-steps", "guide-step-1", "guide-close"]) {
        expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
      }
      expect(app.accessibility("guide-step-2")?.name).toContain(step2Hint);
      expect(app.accessibility("guide-step-3")?.name).toContain(step3Hint);
      expect(app.shows("guide-install")).toBe(false);
      expect(app.texts().join(" ")).not.toContain(".vsix");
      const viewport = app.layout("guide-steps")!;
      const bottom = viewport.y + viewport.height;
      for (const id of ["guide-step-1", "guide-step-2", "guide-step-3"]) {
        const before = app.layout(id)!;
        if (before.clipped) await app.scroll("guide-steps", Math.ceil(before.y + before.height - bottom));
        const after = app.layout(id)!;
        expect(after).toMatchObject({ hidden: false, clipped: false });
        expect(after.y).toBeGreaterThanOrEqual(viewport.y);
        expect(after.y + after.height).toBeLessThanOrEqual(bottom);
      }
      expect(app.texts().join(" ")).not.toContain("%{");
      expect(app.texts().join(" ")).not.toContain("guide.");
      await app.press("guide-close");
      expect(app.shows("guide-dialog")).toBe(false);
      checkOffline(app, storage);
    }
  }
});

test("leaving the guide on first use preserves overview charts and model setup without writes, sends or extra subscriptions", async () => {
  for (const locale of ["zh-CN", "en-US"]) {
    const app = await desktop("macos", locale, "light", { "fixture.history": "0", "fixture.empty": "yes" });
    const storage = app.storage();
    expect(storage["fixture.listeners"]).toBe("1");
    expect(app.shows("overview-setup")).toBe(false);
    expect(app.shows("overview-composition")).toBe(true);
    await app.press("status-help");
    expect(app.shows("guide-dialog")).toBe(true);
    checkOffline(app, storage);
    await app.keyboard.press("escape");
    expect(app.shows("guide-dialog")).toBe(false);
    expect(app.accessibility("nav-overview")?.selected).toBe(true);
    expect(app.layout("overview-add-model")).toMatchObject({ hidden: false, clipped: false });
    checkOffline(app, storage);
    await app.press("overview-add-model");
    await app.press("models-add");
    expect(app.layout("channels-name")).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
    expect(app.storage()["fixture.discoveries"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    checkOffline(app, storage);
  }
});

test("the guide works identically across desktop platforms and Escape preserves the active filter", async () => {
  for (const platform of ["macos", "windows", "linux"] as const) {
    const app = await desktop(platform);
    await app.press("nav-models");
    await app.type("models-search", "beta-2");
    const storage = app.storage();
    await app.press("status-help");
    expect(app.shows("guide-step-1")).toBe(true);
    expect(app.shows("guide-step-2")).toBe(true);
    expect(app.shows("guide-step-3")).toBe(true);
    expect(app.accessibility("guide-step-3")?.name).toContain("Request log");
    await app.keyboard.press("escape");
    expect(app.shows("guide-dialog")).toBe(false);
    expect(app.accessibility("nav-models")?.selected).toBe(true);
    expect(app.value("models-search")).toBe("beta-2");
    expect(app.shows("models-row-beta")).toBe(true);
    checkOffline(app, storage);
  }
});

const guideNavKeys = ["down", "up", "pagedown", "pageup", "end", "home"] as const;

function expectNear(actual: number, expected: number) {
  expect(Math.abs(actual - expected)).toBeLessThan(1);
}

test("a failed gateway does not block help and reopening closes help", async () => {
  const app = await desktop("macos", "en-US", "light", { "fixture.startupFailed": "yes" });
  expect(app.shows("desktop-error")).toBe(true);
  const storage = app.storage();
  await app.press("status-help");
  expect(app.shows("guide-dialog")).toBe(true);
  expect(app.shows("guide-step-1")).toBe(true);
  expect(app.shows("guide-step-2")).toBe(true);
  expect(app.shows("guide-step-3")).toBe(true);
  checkOffline(app, storage);
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.shows("guide-dialog")).toBe(false);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.storage()["fixture.starts"]).toBe("1");
  await app.press("refresh");
  await app.press("status-help");
  expect(app.shows("guide-dialog")).toBe(true);
});

test("keyboard navigation scrolls the guide with arrows, PageDown/PageUp, End and Home while clamping bounds", async () => {
  const app = await desktop("macos");
  await app.setViewport(820, 270);
  const storage = app.storage();
  await app.press("status-help");
  expect(app.shows("guide-dialog")).toBe(true);

  const viewport = app.layout("guide-steps")!;
  const bottom = viewport.y + viewport.height;
  const page = Math.max(1, viewport.height - 32);
  const step1Top = app.layout("guide-step-1")!;
  const step3Top = app.layout("guide-step-3")!;
  const scrollOffset = () => step1Top.y - app.layout("guide-step-1")!.y;

  expect(viewport.height).toBeGreaterThan(32);
  expect(step1Top).toMatchObject({ hidden: false, clipped: false });
  expect(step3Top.clipped).toBe(true);
  expect(step3Top.y + step3Top.height).toBeGreaterThan(bottom);

  // Top boundary clamps upward and Home navigation at offset 0.
  for (const key of ["up", "pageup", "home"] as const) {
    await app.keyboard.press(key);
    expect(scrollOffset()).toBe(0);
  }

  // Arrow keys step by 32pt down and back to the top.
  await app.keyboard.press("down");
  const afterDown = scrollOffset();
  expectNear(afterDown, 32);
  await app.keyboard.press("up");
  expect(scrollOffset()).toBe(0);
  expect(app.layout("guide-step-1")).toMatchObject({ y: step1Top.y, hidden: false, clipped: false });

  // PageDown advances by one page, chains with Down, and PageUp steps back by one page.
  await app.keyboard.press("pagedown");
  const afterPageDown = scrollOffset();
  expect(afterPageDown).toBeGreaterThan(afterDown);
  expectNear(afterPageDown, page);
  await app.keyboard.press("down");
  const afterPageAndDown = scrollOffset();
  expect(afterPageAndDown).toBeGreaterThan(afterPageDown);
  expectNear(afterPageAndDown, afterPageDown + 32);
  await app.keyboard.press("pageup");
  const afterPageUp = scrollOffset();
  expect(afterPageUp).toBeGreaterThan(0);
  expect(afterPageUp).toBeLessThan(afterPageAndDown);
  expectNear(afterPageUp, afterPageAndDown - page);

  // End jumps to the bottom boundary, reveals step 3, and clamps further downward keys.
  await app.keyboard.press("end");
  const endOffset = scrollOffset();
  expect(endOffset).toBeGreaterThan(afterPageAndDown);
  const step3AtEnd = app.layout("guide-step-3")!;
  expect(step3AtEnd).toMatchObject({ hidden: false, clipped: false });
  expect(step3AtEnd.y).toBeGreaterThanOrEqual(viewport.y);
  expect(step3AtEnd.y + step3AtEnd.height).toBeLessThanOrEqual(bottom);
  const step1AtEnd = app.layout("guide-step-1")!;
  expect(step1AtEnd.clipped).toBe(true);
  expect(step1AtEnd.y).toBeLessThan(viewport.y);
  for (const key of ["down", "pagedown", "end"] as const) {
    await app.keyboard.press(key);
    expect(scrollOffset()).toBe(endOffset);
  }

  // Up steps back from the synced bottom offset, and Home returns cleanly to the top.
  await app.keyboard.press("up");
  const afterUpFromEnd = scrollOffset();
  expect(afterUpFromEnd).toBeLessThan(endOffset);
  expectNear(afterUpFromEnd, endOffset - 32);
  await app.keyboard.press("home");
  expect(scrollOffset()).toBe(0);
  expect(app.layout("guide-step-1")).toMatchObject({ y: step1Top.y, hidden: false, clipped: false });
  expect(app.layout("guide-step-3")).toMatchObject({ y: step3Top.y, clipped: true });

  // Closing from the bottom and reopening resets both viewport position and tracked offset.
  await app.keyboard.press("end");
  expect(scrollOffset()).toBe(endOffset);
  await app.press("guide-close");
  expect(app.shows("guide-dialog")).toBe(false);
  await app.press("status-help");
  expect(app.shows("guide-dialog")).toBe(true);
  expect(scrollOffset()).toBe(0);
  expect(app.layout("guide-step-1")).toMatchObject({ y: step1Top.y, hidden: false, clipped: false });
  await app.keyboard.press("down");
  expectNear(scrollOffset(), 32);
  await app.keyboard.press("escape");
  expect(app.shows("guide-dialog")).toBe(false);
  checkOffline(app, storage);
});

test("closing the guide unbinds its navigation shortcuts and leaves the host window interactive", async () => {
  const app = await desktop("macos");
  const overviewStorage = app.storage();

  // Positive control while open, then verify button close unbinds all guide keys.
  await app.press("status-help");
  expect(app.shows("guide-dialog")).toBe(true);
  const whileOpen = app.workCounts();
  await app.keyboard.press("pagedown");
  expect(app.workCounts().ops).toBeGreaterThan(whileOpen.ops);
  await app.press("guide-close");
  expect(app.shows("guide-dialog")).toBe(false);
  const afterButtonClose = app.workCounts();
  for (const key of guideNavKeys) await app.keyboard.press(key);
  expect(app.workCounts().ops).toBe(afterButtonClose.ops);
  expect(app.shows("guide-dialog")).toBe(false);
  checkOffline(app, overviewStorage);

  // Switch to Calls, open and close via Escape, and verify guide shortcuts are unbound.
  await app.press("nav-calls");
  expect(app.accessibility("nav-calls")?.selected).toBe(true);
  expect(app.accessibility("calls-search-mode")?.value).toBe("All fields");
  const callsStorage = app.storage();
  await app.press("status-help");
  expect(app.shows("guide-dialog")).toBe(true);
  const whileOpenOnCalls = app.workCounts();
  await app.keyboard.press("end");
  expect(app.workCounts().ops).toBeGreaterThan(whileOpenOnCalls.ops);
  await app.keyboard.press("home");
  await app.keyboard.press("escape");
  expect(app.shows("guide-dialog")).toBe(false);
  const afterEscapeClose = app.workCounts();
  for (const key of guideNavKeys) await app.keyboard.press(key);
  expect(app.workCounts().ops).toBe(afterEscapeClose.ops);
  expect(app.accessibility("nav-calls")?.selected).toBe(true);
  expect(app.accessibility("calls-search-mode")?.value).toBe("All fields");
  checkOffline(app, callsStorage);

  // Host keyboard controls and navigation remain interactive after closing the guide.
  await app.press("calls-search-mode");
  await app.keyboard.press("pagedown");
  await app.keyboard.press("up");
  await app.keyboard.press("enter");
  expect(app.accessibility("calls-search-mode")?.value).toBe("Exact call ID");
  await app.press("calls-search-mode");
  await app.keyboard.press("end");
  await app.keyboard.press("enter");
  expect(app.accessibility("calls-search-mode")?.value).toBe("Exact session ID");
  await app.press("calls-search-mode");
  await app.keyboard.press("home");
  await app.keyboard.press("down");
  await app.keyboard.press("pageup");
  await app.keyboard.press("enter");
  expect(app.accessibility("calls-search-mode")?.value).toBe("All fields");

  await app.press("nav-models");
  expect(app.accessibility("nav-models")?.selected).toBe(true);
  await app.type("models-search", "alpha-1");
  expect(app.value("models-search")).toBe("alpha-1");
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-row-beta")).toBe(false);
  expect(app.clipboard()).toBe("unchanged");
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  expect(app.dialogs()).toEqual([]);
});
