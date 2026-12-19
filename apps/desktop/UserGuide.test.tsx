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

test("the offline guide explains real Cursor proxy integration in both themes and all three languages", async () => {
  for (const { locale, title, close, proxyHint, step2Hint, step3Hint } of [
    {
      locale: "zh-CN", title: "使用教程", close: "关闭",
      proxyHint: "127.0.0.1", step2Hint: "系统设置", step3Hint: "调用明细",
    },
    {
      locale: "en-US", title: "User guide", close: "Close",
      proxyHint: "127.0.0.1", step2Hint: "System settings", step3Hint: "Request log",
    },
    {
      locale: "pt-BR", title: "Guia de uso", close: "Fechar",
      proxyHint: "127.0.0.1", step2Hint: "Configurações do sistema", step3Hint: "Registro de solicitações",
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

test("leaving the guide on first use preserves channel setup without writes, sends or extra subscriptions", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const app = await desktop("macos", locale, "light", { "fixture.history": "0", "fixture.empty": "yes" });
    const storage = app.storage();
    expect(storage["fixture.listeners"]).toBe("1");
    expect(app.enabled("overview-setup-action")).toBe(true);
    await app.press("status-help");
    expect(app.shows("guide-dialog")).toBe(true);
    checkOffline(app, storage);
    await app.keyboard.press("escape");
    expect(app.shows("guide-dialog")).toBe(false);
    expect(app.accessibility("nav-overview")?.selected).toBe(true);
    expect(app.layout("overview-setup-action")).toMatchObject({ hidden: false, clipped: false });
    checkOffline(app, storage);
    await app.press("overview-setup-action");
    expect(app.layout("channels-name")).toMatchObject({ hidden: false, clipped: false });
    expect(app.shows("models-send")).toBe(false);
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
