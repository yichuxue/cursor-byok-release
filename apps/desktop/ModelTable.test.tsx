import { expect, open, test, type App } from "nsh/test";

function centered(app: App, row: string, labels: string[]) {
  const bounds = app.layout(row)!;
  const middle = bounds.y + bounds.height / 2;
  for (const label of labels) {
    const cell = app.layout(`${row} >> text:${label}`)!;
    expect(cell).toMatchObject({ hidden: false, clipped: false });
    expect(Math.abs(cell.y + cell.height / 2 - middle)).toBeLessThanOrEqual(2);
  }
}

async function revealSetting(app: App, id: string) {
  const panel = app.layout(id)!;
  const viewport = app.layout("settings-scroll")!;
  const overflow = panel.y + panel.height - (viewport.y + viewport.height);
  if (overflow > 0) await app.scroll("settings-scroll", Math.ceil(overflow));
}

test("unified channel and model table centers headings and values at minimum width", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "en-US" });
  await app.press("nav-models");
  centered(app, "channels-header", ["Channel / Model", "Host / Model ID", "Protocol / Default", "Actions"]);
  centered(app, "channels-row-north", ["North", "1", "north.invalid", "OpenAI Chat", "Edit", "Test all"]);
  centered(app, "models-row-alpha", ["Alpha", "200K", "alpha-1", "Default model", "Test"]);
  expect(app.shows("models-history-alpha")).toBe(false);
  expect(app.shows("models-pricing-alpha")).toBe(false);
  expect(app.shows("models-limits-alpha")).toBe(false);
  expect(app.shows("models-batch")).toBe(false);
  expect(app.shows("models-reorder")).toBe(false);
  expect(app.shows("models-no-default")).toBe(false);
  expect(app.layout("channels-enable-north")).toMatchObject({ hidden: false, clipped: false });
  expect(app.layout("channels-batch-test-north")).toMatchObject({ hidden: false, clipped: false });
  expect(app.layout("models-enable-alpha")).toMatchObject({ hidden: false, clipped: false });
  expect(app.layout("models-settings-alpha")).toMatchObject({ hidden: false, clipped: false });
  expect(app.layout("channels-header >> text:Actions")!.x).toBe(app.layout("models-enable-alpha")!.x);
  expect(app.layout("channels-header >> text:Actions")!.x).toBe(app.layout("channels-enable-north")!.x);
});

test("compact search hints preserve the full accessible name and room for the default badge", async () => {
  for (const [locale, hint, label, badge] of [
    ["zh-CN", "模型或渠道", "搜索模型或渠道", "默认模型"],
    ["en-US", "Model or channel", "Search models or channels", "Default model"],
  ]) {
    const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale });
    await app.press("nav-models");
    expect(app.layout(`text:${hint}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility("models-search")?.name).toBe(label);
    expect(app.layout("models-search")!.width).toBeGreaterThanOrEqual(120);
    expect(app.layout(`models-default-alpha >> text:${badge}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.shows("models-clear-default-alpha")).toBe(false);
    expect(app.shows("models-no-default")).toBe(false);
  }
});

test("dark-mode secondary buttons provide clear hover highlight", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "zh-CN", colorScheme: "dark" });
  await app.press("nav-models");
  for (const id of ["models-batch-test", "channels-edit-north", "channels-batch-test-north", "models-settings-alpha", "models-test-alpha"]) {
    const idleBg = app.viewStyle(id)?.backgroundColor;
    await app.hover(id);
    const hoverBg = app.viewStyle(id)?.backgroundColor;
    expect(hoverBg).toBeTruthy();
    expect(hoverBg).not.toBe(idleBg);
    expect(hoverBg).not.toBe("transparent");
  }
});

test("auto-default picks granted models, transfers on disable, and clears when the last model is disabled", async () => {
  for (const [locale, unset] of [["zh-CN", "未设置"], ["en-US", "Not set"]] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, storage: { "fixture.noDefault": "yes" },
    });
    await app.press("nav-models");
    expect(app.shows("models-default-alpha")).toBe(true);
    expect(app.shows("models-no-default")).toBe(false);
    await app.press("channels-edit-north");
    await app.press("channels-model-alpha-1");
    await app.press("models-save");
    expect(app.shows("models-default-beta")).toBe(true);
    expect(app.shows("status-model >> text:Beta")).toBe(true);
    await app.press("channels-edit-south");
    await app.press("channels-model-beta-2");
    await app.press("models-save");
    expect(app.shows("models-default-alpha")).toBe(false);
    expect(app.shows("models-default-beta")).toBe(false);
    expect(app.shows(`status-model >> text:${unset}`)).toBe(true);
  }

  const granted = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US",
    storage: { "fixture.noDefault": "yes", "fixture.missingKey": "north" },
  });
  await granted.press("nav-models");
  expect(granted.shows("models-default-beta")).toBe(true);
  expect(granted.shows("models-default-alpha")).toBe(false);
  expect(granted.shows("status-model >> text:Beta")).toBe(true);
});

test("batch test runs visible enabled models concurrently, opens receipts, and supports per-row and batch cancellation", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {},
  });
  await app.press("nav-models");
  await app.press("models-batch-test");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  expect(app.shows("models-test-status-alpha")).toBe(true);
  expect(app.shows("models-test-status-beta")).toBe(true);
  expect(app.accessibility("models-test-status-alpha")?.name).toBe("1250ms");
  await app.press("models-test-status-alpha");
  expect(app.shows("role:dialog")).toBe(true);
  await app.keyboard.press("escape");

  const slow = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await slow.press("nav-models");
  await slow.press("models-batch-test");
  expect(slow.accessibility("models-batch-test")?.name).toBe("停止测试 (0/2)");
  expect(slow.shows("models-test-status-alpha >> text:测试中…")).toBe(true);
  expect(slow.shows("models-test-status-beta >> text:测试中…")).toBe(true);
  expect(JSON.parse(slow.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  await slow.press("models-batch-test");
  expect(slow.shows("models-test-status-alpha >> text:已取消")).toBe(true);
  expect(slow.shows("models-test-status-beta >> text:已取消")).toBe(true);
  expect(slow.accessibility("models-batch-test")?.name).toBe("批量测试");
  expect(slow.enabled("models-batch-test")).toBe(true);
  expect(JSON.parse(slow.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);

  // Stopping one row during a concurrent batch cancels only that row while the other completes.
  const partial = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await partial.press("nav-models");
  await partial.press("models-batch-test");
  expect(partial.shows("models-stop-alpha")).toBe(true);
  expect(partial.shows("models-stop-beta")).toBe(true);
  await partial.press("models-stop-alpha");
  expect(partial.shows("models-test-status-alpha >> text:已取消")).toBe(true);
  expect(partial.shows("models-test-status-beta >> text:测试中…")).toBe(true);
  expect(partial.accessibility("models-batch-test")?.name).toBe("停止测试 (0/1)");
  await partial.wait(2100);
  expect(partial.accessibility("models-test-status-beta")?.name).toBe("1250ms");
  expect(partial.accessibility("models-batch-test")?.name).toBe("批量测试");
});

test("single-row inline test runs immediately, switches to stop while slow, preserves other badges, and disables keyless rows", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  expect(app.shows("role:dialog")).toBe(false);
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms", disabled: false });
  await app.press("models-test-status-alpha");
  expect(app.shows("model-test-dialog")).toBe(true);
  expect(app.accessibility("model-test-id")?.name).toBe("test-1");
  await app.press("model-test-close");
  expect(app.shows("model-test-dialog")).toBe(false);

  await app.press("models-test-beta");
  expect(app.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  await app.press("models-test-alpha");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha", "beta", "alpha"]);
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "1250ms" });

  for (const [locale, stopLabel, runningLabel, canceledLabel] of [
    ["zh-CN", "停止", "测试中…", "已取消"],
    ["en-US", "Stop", "Testing…", "Canceled"],
  ] as const) {
    const slow = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {}, storage: { "fixture.slow": "yes" },
    });
    await slow.press("nav-models");
    await slow.press("models-test-alpha");
    expect(slow.shows("models-test-alpha")).toBe(false);
    expect(slow.accessibility("models-stop-alpha")).toMatchObject({ role: "button", name: stopLabel, disabled: false });
    expect(slow.layout("models-stop-alpha")).toMatchObject({ hidden: false, clipped: false });
    expect(slow.shows(`models-test-status-alpha >> text:${runningLabel}`)).toBe(true);
    expect(slow.layout("models-test-status-alpha")).toMatchObject({ hidden: false, clipped: false });
    expect(slow.enabled("models-batch-test")).toBe(false);
    expect(slow.enabled("models-test-beta")).toBe(true);
    await slow.press("models-test-beta");
    expect(slow.shows("models-stop-beta")).toBe(true);
    expect(slow.shows(`models-test-status-beta >> text:${runningLabel}`)).toBe(true);
    await slow.press("models-stop-alpha");
    expect(slow.shows("models-stop-alpha")).toBe(false);
    expect(slow.shows("models-stop-beta")).toBe(true);
    expect(slow.enabled("models-test-alpha")).toBe(true);
    expect(slow.enabled("models-batch-test")).toBe(false);
    expect(slow.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: canceledLabel, disabled: false });
    await slow.press("models-stop-beta");
    expect(slow.shows("models-stop-beta")).toBe(false);
    expect(slow.enabled("models-test-beta")).toBe(true);
    expect(slow.enabled("models-batch-test")).toBe(true);
    expect(slow.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: canceledLabel, disabled: false });
    expect(JSON.parse(slow.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  }

  const keyless = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.missingKey": "north" },
  });
  await keyless.press("nav-models");
  expect(keyless.enabled("models-test-alpha")).toBe(false);
  expect(keyless.accessibility("models-test-alpha")?.description).toContain("No API key");
  expect(keyless.enabled("models-test-beta")).toBe(true);
  expect(keyless.storage()["fixture.tests"]).toBeUndefined();
});

test("batch test opens details for failed receipts and continues after credential errors", async () => {
  const failed = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, storage: { "fixture.failed": "yes" },
  });
  await failed.press("nav-models");
  await failed.press("models-batch-test");
  expect(JSON.parse(failed.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  expect(failed.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "Failed" });
  expect(failed.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "Failed" });
  await failed.press("models-test-status-alpha");
  expect(failed.shows("model-test-dialog")).toBe(true);
  expect(failed.accessibility("model-test-id")?.name).toBe("test-1");
  expect(failed.accessibility("model-test-status")?.name).toBe("Test failed");
  await failed.press("model-test-close");
  expect(failed.shows("model-test-dialog")).toBe(false);

  const credError = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.testError": "credentials unavailable" },
  });
  await credError.press("nav-models");
  await credError.press("models-batch-test");
  expect(credError.shows("desktop-error")).toBe(true);
  expect(credError.accessibility("desktop-error")?.name).toContain("Credentials unavailable");
  expect(credError.shows("models-test-status-alpha >> text:Failed")).toBe(true);
  expect(credError.accessibility("models-test-status-beta")?.name).toBe("1250ms");
  expect(JSON.parse(credError.storage()["fixture.tests"])).toContain("beta");
  await credError.press("models-test-status-beta");
  expect(credError.accessibility("model-test-status")?.name).toBe("Test passed");
  await credError.press("model-test-close");
});

test("batch test respects search scope, skips ungranted channels, fits en-US at minimum size, and stops on window close", async () => {
  const searched = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
  });
  await searched.press("nav-models");
  await searched.type("models-search", "beta");
  await searched.press("models-batch-test");
  expect(JSON.parse(searched.storage()["fixture.tests"])).toEqual(["beta"]);
  expect(searched.accessibility("models-test-status-beta")?.name).toBe("1250ms");
  await searched.press("models-clear");
  expect(searched.shows("models-test-status-alpha")).toBe(false);

  const ungranted = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.missingKey": "north" },
  });
  await ungranted.press("nav-models");
  await ungranted.press("models-batch-test");
  expect(JSON.parse(ungranted.storage()["fixture.tests"])).toEqual(["beta"]);
  expect(ungranted.accessibility("models-test-status-beta")?.name).toBe("1250ms");
  expect(ungranted.shows("models-test-status-alpha")).toBe(false);

  const noneGranted = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.missingKey": "north,south" },
  });
  await noneGranted.press("nav-models");
  expect(noneGranted.enabled("models-batch-test")).toBe(false);

  const en = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
  });
  await en.press("nav-models");
  await en.press("models-batch-test");
  for (const id of ["models-batch-test", "models-test-status-alpha", "models-test-status-beta"]) {
    expect(en.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }

  const enSlow = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await enSlow.press("nav-models");
  await enSlow.press("models-batch-test");
  for (const id of ["models-test-status-alpha", "models-test-status-beta"]) {
    expect(enSlow.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }
  await enSlow.press("models-batch-test");
  for (const id of ["models-test-status-alpha", "models-test-status-beta"]) {
    expect(enSlow.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }

  const closed = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await closed.press("nav-models");
  await closed.press("models-batch-test");
  expect(JSON.parse(closed.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  await closed.window("main").pressClose();
  await closed.wait(2500);
  expect(JSON.parse(closed.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  await closed.reopen();
  await closed.press("nav-models");
  expect(closed.enabled("models-batch-test")).toBe(true);
  expect(closed.accessibility("models-batch-test")?.name).toBe("Test all");
  expect(closed.shows("models-test-status-alpha >> text:Canceled")).toBe(true);
  expect(closed.shows("models-test-status-beta >> text:Canceled")).toBe(true);
  expect(JSON.parse(closed.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
});

test("channel protocol selector preserves selected pill on hover and switches cleanly", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "zh-CN" });
  await app.press("nav-models");
  await app.press("models-add");
  expect(app.accessibility("models-protocol-openai-chat")?.checked).toBe("true");
  const initialSelectedBg = app.viewStyle("models-protocol-openai-chat")?.backgroundColor;
  expect(initialSelectedBg).toBeTruthy();

  // Hovering the active protocol keeps its selected background intact.
  await app.hover("models-protocol-openai-chat");
  expect(app.viewStyle("models-protocol-openai-chat")?.backgroundColor).toBe(initialSelectedBg);

  // Hovering an unselected protocol provides distinct hover feedback without shifting layout.
  const beforePos = app.layout("models-protocol-anthropic")!;
  await app.hover("models-protocol-anthropic");
  expect(app.viewStyle("models-protocol-anthropic")?.backgroundColor).not.toBe(initialSelectedBg);
  await app.press("models-protocol-anthropic");
  expect(app.accessibility("models-protocol-anthropic")?.checked).toBe("true");
  expect(app.accessibility("models-protocol-openai-chat")?.checked).toBe("false");
  expect(app.viewStyle("models-protocol-anthropic")?.backgroundColor).toBe(initialSelectedBg);
  expect(Math.abs(app.layout("models-protocol-anthropic")!.x - beforePos.x)).toBeLessThanOrEqual(1);
});

test("global default context presets update fallback badges, keep custom limits, and report write failures", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "en-US" });
  await app.press("nav-models");
  expect(app.accessibility("models-context-alpha")?.name).toBe("Default context 200K");
  expect(app.accessibility("models-context-beta")?.name).toBe("Default context 200K");

  // Set an explicit per-model context window on alpha.
  await app.press("models-settings-alpha");
  await app.type("limits-context", "128000");
  await app.press("limits-save");
  expect(app.accessibility("models-context-alpha")?.name).toBe("Context 128K");

  // Exercise all five presets and verify beta updates while alpha keeps its 128K override.
  await app.press("nav-settings");
  await app.press("settings-tab-models");
  expect(app.accessibility("settings-context-200k")?.checked).toBe("true");
  for (const [preset, badge] of [
    ["356k", "356K"],
    ["500k", "500K"],
    ["800k", "800K"],
    ["1m", "1M"],
    ["200k", "200K"],
  ] as const) {
    if (app.accessibility("nav-settings")?.selected !== true) {
      await app.press("nav-settings");
      await app.press("settings-tab-models");
    }
    await app.press(`settings-context-${preset}`);
    expect(app.accessibility(`settings-context-${preset}`)?.checked).toBe("true");
    expect(app.storage()["fixture.defaultContextWindow"]).toBe(preset);
    await app.press("nav-models");
    expect(app.accessibility("models-context-alpha")?.name).toBe("Context 128K");
    expect(app.accessibility("models-context-beta")?.name).toBe(`Default context ${badge}`);
  }

  // Write failure surfaces desktop-error and keeps the previous preset checked.
  const failed = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US",
    storage: { "fixture.defaultContextFailure": "yes" },
  });
  await failed.press("nav-settings");
  await failed.press("settings-tab-models");
  expect(failed.accessibility("settings-context-200k")?.checked).toBe("true");
  await failed.press("settings-context-1m");
  expect(failed.shows("desktop-error")).toBe(true);
  expect(failed.accessibility("settings-context-200k")?.checked).toBe("true");
  expect(failed.accessibility("settings-context-1m")?.checked).toBe("false");
  expect(failed.storage()["fixture.defaultContextWindow"]).toBeUndefined();
});

test("model settings preserves unsaved drafts across tabs and locks pricing when the model becomes stale", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "en-US" });
  await app.press("nav-models");
  await app.press("models-settings-beta");
  expect(app.accessibility("model-settings-tab-limits")?.checked).toBe("true");
  await app.type("limits-context", "65536");
  await app.type("limits-output", "4096");
  await app.press("model-settings-tab-pricing");
  expect(app.accessibility("model-settings-tab-pricing")?.checked).toBe("true");
  expect(app.shows("pricing-inherit")).toBe(false);
  expect(app.accessibility("pricing-unknown")?.checked).toBe("true");
  await app.press("pricing-custom");
  await app.type("pricing-input", "3.5");
  expect(app.value("pricing-input")).toBe("3.5");
  await app.press("model-settings-tab-limits");
  expect(app.accessibility("model-settings-tab-limits")?.checked).toBe("true");
  expect(app.value("limits-context")).toBe("65536");
  expect(app.value("limits-output")).toBe("4096");
  await app.press("model-settings-tab-pricing");
  expect(app.accessibility("pricing-custom")?.checked).toBe("true");
  expect(app.value("pricing-input")).toBe("3.5");
  await app.press("model-settings-close");
  expect(app.shows("model-settings-dialog")).toBe(false);
  expect(app.storage()["fixture.limitsWrites"]).toBeUndefined();
  expect(app.storage()["fixture.priceWrites"]).toBeUndefined();

  // When a model becomes stale after loading Pricing, switching to Pricing shows pricing-stale and locks save and inputs.
  const stale = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.testChanged": "version" },
    host: { params: { deferModelChange: true } },
  });
  await stale.press("nav-models");
  await stale.press("models-settings-alpha");
  await stale.press("model-settings-tab-pricing");
  await stale.press("pricing-custom");
  expect(stale.enabled("pricing-input")).toBe(true);
  expect(stale.enabled("pricing-save")).toBe(true);
  expect(stale.shows("pricing-stale")).toBe(false);
  await stale.press("model-settings-tab-limits");
  await stale.host.send("changeModel", {});
  expect(stale.shows("limits-stale")).toBe(true);
  expect(stale.enabled("limits-save")).toBe(false);
  await stale.press("model-settings-tab-pricing");
  expect(stale.shows("pricing-stale")).toBe(true);
  expect(stale.enabled("pricing-save")).toBe(false);
  for (const field of ["input", "output", "cacheRead", "cacheWrite", "unknown", "custom"]) {
    expect(stale.enabled(`pricing-${field}`)).toBe(false);
  }
  await stale.press("model-settings-close");
  expect(stale.storage()["fixture.priceWrites"]).toBeUndefined();

  // Becoming stale before ever opening Pricing still shows pricing-stale and skips loading prices.
  const staleEarly = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.testChanged": "version" },
    host: { params: { deferModelChange: true } },
  });
  await staleEarly.press("nav-models");
  await staleEarly.press("models-settings-alpha");
  await staleEarly.host.send("changeModel", {});
  await staleEarly.press("model-settings-tab-pricing");
  expect(staleEarly.shows("pricing-stale")).toBe(true);
  expect(staleEarly.enabled("pricing-save")).toBe(false);
  expect(staleEarly.storage()["fixture.priceReads"]).toBeUndefined();
  await staleEarly.press("model-settings-close");
});

test("failed batch stop rolls back without skipping queued models, single tests defer snapshot refreshes, and badges stay scoped", async () => {
  // Failed cancelTest() pauses workers while awaiting, rolls back stopping state, and lets all queued models finish.
  const rollback = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.orderCatalog": "yes", "fixture.slow": "yes", "fixture.slowCancelTest": "2200", "fixture.cancelTestError": "cancel failed" },
  });
  await rollback.press("nav-models");
  await rollback.press("models-batch-test");
  expect(rollback.accessibility("models-batch-test")?.name).toBe("Stop (0/14)");
  await rollback.press("models-batch-test");
  expect(rollback.accessibility("models-batch-test")?.name).toBe("Stopping…");
  await rollback.wait(2100);
  expect(rollback.accessibility("models-batch-test")?.name).toBe("Stopping…");
  expect(JSON.parse(rollback.storage()["fixture.tests"])).toHaveLength(6);
  await rollback.wait(200);
  expect(rollback.shows("desktop-error")).toBe(true);
  expect(rollback.accessibility("models-batch-test")?.name).toBe("Stop (6/14)");
  expect(JSON.parse(rollback.storage()["fixture.tests"])).toHaveLength(12);
  await rollback.wait(4500);
  expect(rollback.accessibility("models-batch-test")?.name).toBe("Test all");
  expect(JSON.parse(rollback.storage()["fixture.tests"])).toHaveLength(14);
  expect(rollback.accessibility("models-test-status-shared-11")?.name).toBe("1250ms");

  // Concurrent single-row tests defer snapshot.refetch() until all active single tests finish.
  const concurrent = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.slow": "yes" },
  });
  await concurrent.press("nav-models");
  const readsBefore = Number(concurrent.storage()["fixture.reads"]);
  await concurrent.press("models-test-alpha");
  await concurrent.press("models-test-beta");
  expect(Number(concurrent.storage()["fixture.reads"])).toBe(readsBefore);
  await concurrent.wait(2100);
  expect(Number(concurrent.storage()["fixture.reads"])).toBe(readsBefore + 1);
  expect(concurrent.accessibility("models-test-status-alpha")?.name).toBe("1250ms");
  expect(concurrent.accessibility("models-test-status-beta")?.name).toBe("1250ms");

  // Editing one channel clears only its own badges; scoped batch preserves hidden channels' badges.
  await concurrent.press("channels-edit-south");
  await concurrent.press("models-save");
  expect(concurrent.shows("models-test-status-alpha")).toBe(true);
  expect(concurrent.shows("models-test-status-beta")).toBe(false);

  await concurrent.type("models-search", "beta");
  await concurrent.press("models-batch-test");
  await concurrent.wait(2100);
  await concurrent.press("models-clear");
  expect(concurrent.accessibility("models-test-status-alpha")?.name).toBe("1250ms");
  expect(concurrent.accessibility("models-test-status-beta")?.name).toBe("1250ms");

  // Opening ModelTestDetails for a credential failure replaces desktop-error instead of stacking duplicate toasts.
  const cred = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.testError": "credentials unavailable" },
  });
  await cred.press("nav-models");
  await cred.press("models-test-alpha");
  expect(cred.shows("desktop-error")).toBe(true);
  await cred.press("models-test-status-alpha");
  expect(cred.shows("model-test-dialog")).toBe(true);
  expect(cred.shows("desktop-error")).toBe(false);
  expect(cred.shows("toast-desktop-error")).toBe(false);
  expect(cred.shows("model-test-details-issue")).toBe(true);
  expect(cred.texts().filter(text => text.includes("Credentials unavailable"))).toHaveLength(1);
});

test("first-use hint stays visible during batch testing so the table does not jump vertically", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {},
    storage: { "fixture.history": "0", "fixture.slow": "yes" },
  });
  await app.press("nav-models");
  expect(app.shows("setup-choose")).toBe(true);
  const tableBefore = app.layout("channels-table")!.y;
  await app.press("models-batch-test");
  expect(app.shows("setup-choose")).toBe(true);
  expect(app.layout("channels-table")!.y).toBe(tableBefore);
});

test("channel and model switches mute models in place without shifting layout and reconcile defaults", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {},
  });
  await app.press("nav-models");
  const tableBefore = app.layout("channels-table")!;
  const alphaRowBefore = app.layout("models-row-alpha")!;

  // Muting a model keeps its row in place and transfers default to Beta, while model testing stays unaffected.
  await app.press("models-enable-alpha");
  expect(app.accessibility("models-enable-alpha")?.checked).toBe("false");
  expect(app.shows("models-muted-alpha")).toBe(true);
  expect(app.accessibility("models-muted-alpha")?.name).toBe("已屏蔽");
  expect(app.shows("models-default-beta")).toBe(true);
  expect(app.shows("status-model >> text:Beta")).toBe(true);
  expect(app.layout("channels-table")).toMatchObject({ height: tableBefore.height, y: tableBefore.y });
  expect(app.layout("models-row-alpha")).toMatchObject({ height: alphaRowBefore.height, y: alphaRowBefore.y });

  // Model testing ignores mute switches: top-bar batch test still tests both Alpha and Beta.
  await app.press("models-batch-test");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha", "beta"]);
  expect(app.accessibility("models-test-status-alpha")?.name).toBe("1250ms");
  expect(app.accessibility("models-test-status-beta")?.name).toBe("1250ms");

  // Re-enabling Alpha preserves its test badge and restores it as effective default since configuredDefault was cleared on mute.
  await app.press("models-enable-alpha");
  expect(app.accessibility("models-enable-alpha")?.checked).toBe("true");
  expect(app.shows("models-muted-alpha")).toBe(false);
  expect(app.accessibility("models-test-status-alpha")?.name).toBe("1250ms");
  expect(app.shows("models-default-alpha")).toBe(true);

  // Muting a whole channel marks the channel & child models muted, reconciles default, and keeps layout fixed.
  await app.press("models-set-default-beta");
  expect(app.shows("models-default-beta")).toBe(true);
  await app.press("channels-enable-south");
  expect(app.accessibility("channels-enable-south")?.checked).toBe("false");
  expect(app.shows("channels-muted-south")).toBe(true);
  expect(app.accessibility("channels-muted-south")?.name).toBe("已屏蔽");
  expect(app.shows("models-muted-beta")).toBe(true);
  expect(app.accessibility("models-muted-beta")?.name).toBe("渠道已屏蔽");
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.shows("status-model >> text:Alpha")).toBe(true);
  expect(app.layout("channels-table")).toMatchObject({ height: tableBefore.height, y: tableBefore.y });

  // Re-enabling the channel restores child model state without losing its individual switch.
  await app.press("channels-enable-south");
  expect(app.accessibility("channels-enable-south")?.checked).toBe("true");
  expect(app.shows("channels-muted-south")).toBe(false);
  expect(app.shows("models-muted-beta")).toBe(false);
  expect(app.accessibility("models-enable-beta")?.checked).toBe("true");

  // First-use setup banner switches to enable hint when all channels are muted.
  const firstUse = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.history": "0" },
  });
  await firstUse.press("nav-models");
  await firstUse.press("channels-enable-north");
  await firstUse.press("channels-enable-south");
  expect(firstUse.accessibility("setup-choose")?.name).toBe(
    "Enable a channel or model switch, or edit a channel to select models before testing.",
  );
});

test("per-channel batch test runs only that channel's models, supports stopping, and works on muted channels", async () => {
  for (const [locale, batchLabel, stopLabel] of [
    ["zh-CN", "批量测试", "停止 (0/1)"],
    ["en-US", "Test all", "Stop (0/1)"],
  ] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {},
    });
    await app.press("nav-models");
    expect(app.layout("channels-batch-test-north")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("channels-batch-test-south")).toMatchObject({ hidden: false, clipped: false });

    await app.press("channels-batch-test-south");
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["beta"]);
    expect(app.accessibility("models-test-status-beta")?.name).toBe("1250ms");
    expect(app.shows("models-test-status-alpha")).toBe(false);

    // Muting North still allows per-channel batch test on North (testing ignores mute switches).
    await app.press("channels-enable-north");
    expect(app.enabled("channels-batch-test-north")).toBe(true);
    await app.press("channels-batch-test-north");
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["beta", "alpha"]);
    expect(app.accessibility("models-test-status-alpha")?.name).toBe("1250ms");

    const slow = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {}, storage: { "fixture.slow": "yes" },
    });
    await slow.press("nav-models");
    await slow.press("channels-batch-test-north");
    expect(slow.shows(`channels-batch-test-north >> text:${stopLabel}`)).toBe(true);
    expect(slow.layout("channels-batch-test-north")).toMatchObject({ hidden: false, clipped: false });
    expect(slow.enabled("channels-batch-test-south")).toBe(false);
    expect(slow.shows("models-test-status-beta")).toBe(false);
    await slow.press("channels-batch-test-north");
    expect(slow.shows(`channels-batch-test-north >> text:${batchLabel}`)).toBe(true);
    expect(slow.enabled("channels-batch-test-south")).toBe(true);
  }
});

test("stopping a single-row model test keeps stop button and test badge unclipped at 820x558 in zh-CN and en-US", async () => {
  for (const [locale, stoppingLabel, runningLabel, canceledLabel, defaultLabel] of [
    ["zh-CN", "正在停止…", "测试中…", "已取消", "默认模型"],
    ["en-US", "Stopping…", "Testing…", "Canceled", "Default model"],
  ] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {},
      storage: { "fixture.slow": "yes", "fixture.slowCancelTest": "600" },
    });
    await app.press("nav-models");
    await app.press("models-test-alpha");
    await app.press("models-stop-alpha");
    expect(app.enabled("models-stop-alpha")).toBe(false);
    expect(app.shows(`models-stop-alpha >> text:${stoppingLabel}`)).toBe(true);
    expect(app.shows(`models-test-status-alpha >> text:${runningLabel}`)).toBe(true);
    expect(app.layout("models-stop-alpha")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout(`models-stop-alpha >> text:${stoppingLabel}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("models-test-status-alpha")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout(`models-test-status-alpha >> text:${runningLabel}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("models-row-alpha >> text:Alpha")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("models-row-alpha >> text:alpha-1")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout(`models-default-alpha >> text:${defaultLabel}`)).toMatchObject({ hidden: false, clipped: false });
    await app.wait(700);
    expect(app.shows("models-stop-alpha")).toBe(false);
    expect(app.accessibility("models-test-status-alpha")?.name).toBe(canceledLabel);
  }
});

test("channel and model toggle stale or generic failures roll back switches, show scoped toasts, and clear on retry", async () => {
  for (const [locale, staleText, channelFailedText, modelFailedText] of [
    ["en-US", "Channel changed. Refreshed — try again.", "Could not update channel status. Try again.", "Could not update model status. Try again."],
    ["zh-CN", "渠道已变更，已刷新状态，请重试。", "更新渠道状态失败，请重试。", "更新模型状态失败，请重试。"],
  ] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {},
    });
    await app.press("nav-models");

    // Stale channel toggle refreshes revision, keeps switch rolled back, and retry clears the error toast.
    await app.host.send("changeChannel", { id: "north", silent: true });
    await app.press("channels-enable-north");
    expect(app.shows("channel-toggle-error")).toBe(true);
    expect(app.accessibility("channel-toggle-error")?.name).toBe(staleText);
    expect(app.accessibility("channels-enable-north")?.checked).toBe("true");
    await app.press("channels-enable-north");
    expect(app.shows("channel-toggle-error")).toBe(false);
    expect(app.accessibility("channels-enable-north")?.checked).toBe("false");

    // Generic channel toggle failure keeps switch rolled back and retry succeeds & clears toast.
    await app.host.send("setToggleError", { target: "channel", reason: "write failed" });
    await app.press("channels-enable-north");
    expect(app.shows("channel-toggle-error")).toBe(true);
    expect(app.accessibility("channel-toggle-error")?.name).toBe(channelFailedText);
    expect(app.accessibility("channels-enable-north")?.checked).toBe("false");
    await app.press("channels-enable-north");
    expect(app.shows("channel-toggle-error")).toBe(false);
    expect(app.accessibility("channels-enable-north")?.checked).toBe("true");

    // Stale model toggle shows table-scoped stale toast, rolls back, and retry clears toast.
    await app.host.send("changeChannel", { id: "south", silent: true });
    await app.press("models-enable-beta");
    expect(app.shows("model-toggle-error")).toBe(true);
    expect(app.accessibility("model-toggle-error")?.name).toBe(staleText);
    expect(app.accessibility("models-enable-beta")?.checked).toBe("true");
    await app.press("models-enable-beta");
    expect(app.shows("model-toggle-error")).toBe(false);
    expect(app.accessibility("models-enable-beta")?.checked).toBe("false");

    // Generic model toggle failure rolls back and retry clears toast.
    await app.host.send("setToggleError", { target: "model", reason: "write failed" });
    await app.press("models-enable-beta");
    expect(app.shows("model-toggle-error")).toBe(true);
    expect(app.accessibility("model-toggle-error")?.name).toBe(modelFailedText);
    expect(app.accessibility("models-enable-beta")?.checked).toBe("false");
    await app.press("models-enable-beta");
    expect(app.shows("model-toggle-error")).toBe(false);
    expect(app.accessibility("models-enable-beta")?.checked).toBe("true");
  }
});

test("mute switches lock during single or batch tests and on read-only channels, while channel batch test disables keyless and empty channels", async () => {
  // Single-row test disables all channel & model mute switches until stopped.
  const single = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.slow": "yes" },
  });
  await single.press("nav-models");
  await single.press("models-test-alpha");
  for (const id of ["channels-enable-north", "channels-enable-south", "models-enable-alpha", "models-enable-beta"]) {
    expect(single.enabled(id)).toBe(false);
  }
  await single.press("models-stop-alpha");
  for (const id of ["channels-enable-north", "channels-enable-south", "models-enable-alpha", "models-enable-beta"]) {
    expect(single.enabled(id)).toBe(true);
  }

  // Batch test disables all channel & model mute switches until stopped.
  await single.press("models-batch-test");
  for (const id of ["channels-enable-north", "channels-enable-south", "models-enable-alpha", "models-enable-beta"]) {
    expect(single.enabled(id)).toBe(false);
  }
  await single.press("models-batch-test");
  for (const id of ["channels-enable-north", "channels-enable-south", "models-enable-alpha", "models-enable-beta"]) {
    expect(single.enabled(id)).toBe(true);
  }

  // Read-only channels disable mute switches, edit, model settings, and delete while keeping testing enabled.
  const readOnly = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.readOnlyChannel": "north" },
  });
  await readOnly.press("nav-models");
  for (const id of [
    "channels-enable-north", "channels-edit-north", "channels-delete-north",
    "models-enable-alpha", "models-settings-alpha", "models-delete-alpha",
  ]) {
    expect(readOnly.enabled(id)).toBe(false);
  }
  for (const id of [
    "channels-batch-test-north", "models-test-alpha",
    "channels-enable-south", "channels-edit-south", "channels-delete-south",
    "models-enable-beta", "models-settings-beta", "models-delete-beta",
  ]) {
    expect(readOnly.enabled(id)).toBe(true);
  }

  // Per-channel batch test is disabled on keyless and empty channels.
  const keyless = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.missingKey": "north" },
  });
  await keyless.press("nav-models");
  expect(keyless.enabled("channels-batch-test-north")).toBe(false);
  expect(keyless.accessibility("channels-batch-test-north")?.description).toContain("No API key");
  expect(keyless.enabled("channels-batch-test-south")).toBe(true);

  const emptyChannel = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.emptyChannel": "north" },
  });
  await emptyChannel.press("nav-models");
  expect(emptyChannel.shows("channels-empty-north")).toBe(true);
  expect(emptyChannel.enabled("channels-batch-test-north")).toBe(false);
  expect(emptyChannel.enabled("channels-batch-test-south")).toBe(true);
});

test("toggling a child model switch while its parent channel is muted keeps channel-muted status and preserves the child state on restore", async () => {
  for (const [locale, channelMutedLabel, modelMutedLabel] of [
    ["zh-CN", "渠道已屏蔽", "已屏蔽"],
    ["en-US", "Channel muted", "Muted"],
  ] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {},
    });
    await app.press("nav-models");
    await app.press("channels-enable-south");
    expect(app.accessibility("channels-enable-south")?.checked).toBe("false");
    expect(app.accessibility("models-enable-beta")?.checked).toBe("true");
    expect(app.accessibility("models-muted-beta")?.name).toBe(channelMutedLabel);

    // Turning the child model off while its channel is muted keeps the channel-muted label.
    await app.press("models-enable-beta");
    expect(app.accessibility("models-enable-beta")?.checked).toBe("false");
    expect(app.accessibility("models-muted-beta")?.name).toBe(channelMutedLabel);

    // Re-enabling the parent channel preserves the child's off state and switches its label to model-muted.
    await app.press("channels-enable-south");
    expect(app.accessibility("channels-enable-south")?.checked).toBe("true");
    expect(app.accessibility("models-enable-beta")?.checked).toBe("false");
    expect(app.accessibility("models-muted-beta")?.name).toBe(modelMutedLabel);

    // Re-enabling the child model makes it active again.
    await app.press("models-enable-beta");
    expect(app.accessibility("models-enable-beta")?.checked).toBe("true");
    expect(app.shows("models-muted-beta")).toBe(false);
  }
});

test("model test details formats zero duration, tiny rates, singular estimates, and unavailable durations", async () => {
  const en = ["Model test details", "First valid response", "Total duration", "Output tokens", "Average output rate"] as const;
  const zh = ["模型测试详情", "首个有效响应", "总耗时", "输出 Token", "平均输出速度"] as const;
  const cases: [string, Record<string, string>, string, readonly [string, string, string, string, string], readonly [string, string, string, string]][] = [
    ["en-US", { "fixture.testMetrics": JSON.stringify({ firstValidResponseMs: 0, durationMs: 0, outputTokens: "120", tokensPerSecond: 96 }) },
      "0ms", en, ["0 ms", "0 ms", "120 tokens", "—"]],
    ["en-US", { "fixture.testMetrics": JSON.stringify({ firstValidResponseMs: 80, durationMs: 1250, outputTokens: "2", tokensPerSecond: 0.004 }) },
      "1250ms", en, ["80 ms", "1250 ms", "2 tokens", "<0.01 tokens/s"]],
    ["en-US", { "fixture.testMetrics": JSON.stringify({ firstValidResponseMs: 80, durationMs: 1250, outputTokens: "0", tokensPerSecond: 0 }) },
      "1250ms", en, ["80 ms", "1250 ms", "0 tokens", "0 tokens/s"]],
    ["en-US", { "fixture.estimatedTest": "yes", "fixture.testMetrics": JSON.stringify({ firstValidResponseMs: 80, durationMs: 1000, outputTokens: "1", tokensPerSecond: 1 }) },
      "1000ms", en, ["80 ms", "1000 ms", "1 token (estimated)", "1 token/s (estimated)"]],
    ["zh-CN", { "fixture.estimatedTest": "yes", "fixture.testMetrics": JSON.stringify({ firstValidResponseMs: null, durationMs: -1, outputTokens: "1", tokensPerSecond: 50 }) },
      "通过", zh, ["—", "—", "1 Token (估计)", "—"]],
  ];
  for (const [locale, storage, badge, [dialog, ...descriptions], values] of cases) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {}, storage,
    });
    await app.press("nav-models");
    await app.press("models-test-alpha");
    expect(app.accessibility("models-test-status-alpha")).toMatchObject({
      role: "button", name: badge, description: dialog, disabled: false,
    });
    await app.press("models-test-status-alpha");
    expect(app.accessibility("model-test-dialog")).toMatchObject({ role: "dialog", name: dialog });
    for (const [index, id] of ["test-first-event", "test-duration", "test-output", "test-throughput"].entries()) {
      expect(app.accessibility(id)).toMatchObject({ name: values[index], description: descriptions[index] });
      expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("model-test-close");
    expect(app.shows("model-test-dialog")).toBe(false);
  }
});
