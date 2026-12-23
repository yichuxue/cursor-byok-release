import { expect, open, test } from "nsh/test";

function desktop(storage?: Record<string, string>, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 1120, height: 760, locale, storage });
}

const observedLocally = {
  name: "Connected",
  description: "Cursor requests have been verified through the local proxy.",
};

const pendingVerification = {
  name: "Pending",
  description: "Local proxy is ready and waiting for the first Cursor request.",
};

const inferenceScope = "Starts the local HTTPS proxy and applies Cursor proxy settings to route selected models to your channels. Turning off restores Cursor settings.";

test("system language resolves regional variants and returns after a manual override", async () => {
  for (const [locale, label] of [
    ["zh-Hans-US", "界面语言"], ["en-GB", "Interface language"], ["fr-FR", "Interface language"],
  ]) {
    const app = await desktop(undefined, locale);
    await app.press("nav-settings");
    expect(app.texts()).toContain(label);
    await app.press("settings-language-en-US");
    expect(app.texts()).toContain("Interface language");
    await app.press("settings-language-system");
    expect(app.texts()).toContain(label);
  }
});

test("desktop chrome and the usage charts fit the smallest window", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-Hans-US", colorScheme: "light",
  });
  expect(app.layout("desktop-header")).toMatchObject({ height: 52, width: 820 });
  expect(app.layout("desktop-status")).toMatchObject({ height: 34, width: 820 });
  expect(app.count("role:tab")).toBe(4);
  for (const selector of ["overview-metrics", "overview-trend", "overview-composition", "overview-heatmap", "status-theme"]) {
    expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.texts()).toContain("365 天活跃热力图");
  await app.press("status-model");
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("status-theme");
  expect(app.storage()["settings.theme"]).toBe("dark");
  expect(app.layout("status-database")).toMatchObject({ hidden: false, clipped: false });
  await app.press("nav-settings");
  expect(app.layout("settings-tabs")).toMatchObject({ hidden: false, clipped: false });
  expect(app.shows("updater-card")).toBe(true);
  await app.press("settings-tab-proxy");
  expect(app.shows("cursor-proxy-card")).toBe(true);
  expect(app.shows("remote-ssh-card")).toBe(true);
  await app.press("settings-tab-models");
  expect(app.shows("default-context-panel")).toBe(true);
  await app.press("settings-tab-tools");
  expect(app.shows("advanced-tools-storage-card")).toBe(true);
  await app.press("settings-tab-data");
  expect(app.shows("advanced-backup-card")).toBe(true);
  await app.press("nav-calls");
  expect(app.layout("text:alpha-1")?.width).toBeGreaterThanOrEqual(100);
});

test("an empty overview selection opens an empty log and can be cleared independently", async () => {
  const app = await desktop();
  const query = () => JSON.parse(app.storage()["fixture.overview"]);
  expect(app.accessibility("range-month")?.selected).toBe(true);
  expect(query().granularity).toBe("day");
  await app.press("range-tenMinutes");
  expect(query().endMs - query().startMs).toBe(600_000);
  await app.press("range-custom");
  await app.clear("range-start");
  await app.type("range-start", "2024-02-30 09:00");
  expect(app.accessibility("range-apply")?.disabled).toBe(true);
  await app.press("range-cancel");
  expect(app.accessibility("range-tenMinutes")?.selected).toBe(true);
  await app.press("range-custom");
  await app.press("range-model-beta");
  await app.press("range-day");
  expect(query()).toMatchObject({ granularity: "hour", modelIds: ["beta"] });
  expect(query().endMs - query().startMs).toBe(86_400_000);
  expect(app.texts()).toContain("No usage in this period");
  expect(app.texts()).toContain("$0.00");
  expect(app.texts()).not.toContain("$0.18");
  await app.press("overview-view-calls");
  expect(app.texts()).toContain("No matching requests");
  expect(app.texts()).not.toContain("beta-2");
  expect(app.accessibility("calls-scope")?.name).toContain("Beta");
  await app.press("calls-clear-scope");
  expect(app.shows("calls-scope")).toBe(false);
  expect(app.texts()).toContain("alpha-1");
  expect(app.texts()).toContain("beta-2");
  await app.press("nav-overview");
  expect(query().modelIds).toEqual(["beta"]);
  await app.press("range-week");
  expect(query().modelIds).toEqual([]);
  expect(query().endMs - query().startMs).toBe(7 * 86_400_000);
  expect(app.texts()).toContain("$0.18");
});

test("overview links keep the exact displayed time and model selection when refreshed and reopened", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {},
  });
  const query = () => JSON.parse(app.storage()["fixture.callQuery"]);
  await app.press("nav-calls");
  expect(app.shows("calls-clear-scope")).toBe(false);
  await app.press("nav-overview");
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  const { startMs, endMs, modelIds } = JSON.parse(app.storage()["fixture.overview"]);
  const scope = { startMs, endMs, modelIds };
  expect(modelIds).toEqual(["alpha"]);
  await app.wait(5000);
  await app.press("overview-calls-completed");
  expect(query().scope).toEqual(scope);
  expect(app.texts()).toContain("1–1 of 1");
  expect(app.texts()).toContain("alpha-1");
  await app.press("calls-filter-all");
  expect(app.texts()).not.toContain("beta-2");
  await app.type("calls-search", "thread");
  await app.wait(200);
  await app.press("refresh");
  expect(query()).toMatchObject({ scope, search: "thread" });
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-calls");
  expect(query()).toMatchObject({ scope, search: "thread" });
  await app.press("calls-clear-scope");
  expect(query()).toMatchObject({ scope: null, search: "thread", page: 1 });
  expect(app.texts()).toContain("1–2 of 2");
});

test("missing historical prices leave recorded token totals intact", async () => {
  const app = await desktop({ "fixture.pricing": "missing" });
  expect(app.texts()).toContain("Prompt 1.3K");
  expect(app.texts()).toContain("Unpriced calls · 3");
  expect(app.texts()).toContain("—");
  expect(app.texts()).toContain("Cache —");
  expect(app.texts()).not.toContain("$0.00");
  expect(app.texts()).not.toContain("$0.18");
  await app.press("range-custom");
  await app.press("range-model-beta");
  await app.press("range-day");
  expect(app.texts()).not.toContain("Unpriced calls · 3");
  expect(app.texts()).toContain("$0.00");
});

test("the known subtotal stays visible when some calls lack a price, even at zero", async () => {
  for (const [locale, pricing, subtotal, detail] of [
    ["en-US", "partial", "$0.18*", "Unpriced calls · 2"],
    ["zh-CN", "partial-zero", "$0.00*", "未计价 2 次"],
  ]) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, storage: { "fixture.pricing": pricing },
    });
    expect(app.texts()).toContain(subtotal);
    expect(app.texts()).toContain(detail);
    expect(app.layout(`text:${detail}`)).toMatchObject({ hidden: false, clipped: false });
  }
});

test("a positive subcent estimate is distinct from zero", async () => {
  const app = await desktop({ "fixture.pricing": "subcent" });
  expect(app.texts()).toContain("<$0.01");
  expect(app.texts()).toContain("Cache <$0.01");
  expect(app.texts()).toContain("Cache savings <$0.01");
  expect(app.texts()).not.toContain("$0.00");
});

test("the request log shows the call estimate or explains missing rates and usage", async () => {
  for (const [locale, pricing, label, message] of [
    ["en-US", "subcent", "Est. cost · $0.000197", "Local estimate at call time. See your provider’s bill for actual charges."],
    ["en-US", "partial-zero", "Est. cost · $0.00", "Local estimate at call time. See your provider’s bill for actual charges."],
    ["zh-CN", "missing", "费用估算 · —", "本次调用缺少当时的单价或用量记录。"],
  ]) {
    const app = await desktop({ "fixture.pricing": pricing }, locale);
    await app.press("nav-calls");
    await app.press("call-status-one");
    expect(app.texts()).toContain(label);
    expect(app.texts()).toContain(message);
    expect(app.layout("call-estimated-cost")).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("a slow usage query cannot overwrite the next filter", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {}, storage: { "fixture.slowUsage": "yes" },
  });
  await app.press("range-hour");
  expect(app.shows("overview-metrics")).toBe(false);
  await app.press("range-custom");
  await app.press("range-model-beta");
  await app.press("range-day");
  await app.wait(600);
  expect(app.texts()).toContain("No usage in this period");
  expect(app.texts()).not.toContain("$0.18");
});

test("a failed startup shows recovery advice instead of an empty database and allows retry", async () => {
  const app = await desktop({ "fixture.startupFailed": "yes" }, "zh-CN");
  expect(app.texts()).toContain("无法读取或升级本地数据库，未切换到空库。请退出其他 Cursor BYOK 实例，检查磁盘空间后重试。");
  expect(app.texts()).not.toContain("internal database details");
  expect(app.shows("overview-add-model")).toBe(false);
  expect(app.shows("cursor-toggle")).toBe(false);
  expect(app.accessibility("refresh")?.name).toBe("重试");
  await app.press("nav-models");
  expect(app.shows("models-add")).toBe(false);
  await app.press("refresh");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.shows("models-default-alpha")).toBe(true);
});

test("a usage failure leaves settings and the request log available", async () => {
  const app = await desktop({ "fixture.usageFailure": "yes" });
  expect(app.shows("overview-retry")).toBe(true);
  expect(app.shows("overview-metrics")).toBe(false);
  await app.press("nav-calls");
  expect(app.texts()).toContain("alpha-1");
  await app.press("nav-settings");
  await app.press("settings-tab-proxy");
  expect(app.shows("cursor-proxy-card")).toBe(true);
});

test("Cursor takeover shows pending status until a proxy request arrives and model tests cannot verify it", async () => {
  const app = await desktop();
  expect(app.count("role:switch")).toBe(1);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  expect(app.shows("cursor-agents-status")).toBe(false);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
  expect(app.shows("cursor-app-status")).toBe(false);
  expect(app.accessibility("cursor-editor-status")).toMatchObject(pendingVerification);
  expect(app.shows("cursor-agents-status")).toBe(false);
  expect(app.texts()).not.toContain("Agents Window");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.press("nav-settings");
  await app.press("settings-tab-proxy");
  expect(app.accessibility("cursor-proxy-url")?.name).toBe("http://127.0.0.1:49152");
  expect(app.accessibility("cursor-settings-applied")?.name).toBe("Cursor settings applied");
  await app.press("nav-models");
  await app.press("models-test-alpha");
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.accessibility("cursor-editor-status")).toMatchObject(pendingVerification);
});

test("toggling Cursor takeover before CA trust navigates to Settings and walks through CA initialization", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, clipboard: "unchanged",
    storage: { "fixture.caState": "missing" },
  });
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  expect(app.accessibility("nav-settings")?.selected).toBe(true);
  expect(app.accessibility("cursor-ca-state")?.name).toBe("CA missing");
  expect(app.accessibility("cursor-ca-required")?.role).toBe("alert");
  expect(app.shows("cursor-ca-init")).toBe(true);

  await app.press("cursor-ca-init");
  expect(app.storage()["fixture.caInits"]).toBe("1");
  expect(app.accessibility("cursor-ca-state")?.name).toBe("CA untrusted");
  expect(app.shows("cursor-ca-init")).toBe(false);
  expect(app.accessibility("cursor-ca-command")?.name).toContain("security add-trusted-cert");
  expect(app.clipboard()).toBe("unchanged");
  await app.press("cursor-ca-copy");
  expect(app.accessibility("cursor-ca-copy")?.selected).toBe(true);
  expect(app.accessibility("cursor-ca-copy-hint")?.name).toContain("⌘C");
  expect(app.clipboard()).toBe("unchanged");

  await app.host.send("setCaState", { state: "ready" });
  expect(app.accessibility("cursor-ca-state")?.name).toBe("CA trusted");
  expect(app.shows("cursor-ca-command")).toBe(false);
  expect(app.shows("cursor-ca-required")).toBe(false);

  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
  expect(app.accessibility("cursor-editor-status")).toMatchObject(pendingVerification);
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([true]);

  await app.host.send("setCaState", { state: "invalid" });
  expect(app.accessibility("cursor-editor-status")).toMatchObject({ role: "button", name: "Trust CA" });
  expect(app.shows("cursor-ca-init")).toBe(true);
  await app.press("nav-overview");
  expect(app.accessibility("nav-overview")?.selected).toBe(true);
  await app.press("cursor-editor-status");
  expect(app.accessibility("nav-settings")?.selected).toBe(true);
});

test("stale ready CA state on Cursor toggle refreshes snapshot, opens Settings, highlights CA card, and re-reveals on repeat press", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, clipboard: "unchanged",
  });
  // CA becomes untrusted silently while UI snapshot still holds stale caState === "ready".
  await app.host.send("setCaState", { state: "untrusted", silent: true });
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.accessibility("nav-settings")?.selected).toBe(true);
  expect(app.accessibility("cursor-ca-state")?.name).toBe("CA untrusted");
  expect(app.accessibility("cursor-ca-required")?.role).toBe("alert");
  expect(app.shows("cursor-ca-command")).toBe(true);

  // Selected cursor-ca-copy keeps its accent fill even while hovered.
  await app.press("cursor-ca-copy");
  await app.hover("cursor-ca-copy");
  expect(app.accessibility("cursor-ca-copy")?.selected).toBe(true);
  expect(app.viewStyle("cursor-ca-copy")?.backgroundColor).toBe("#e6f5efff");

  // Dismissing the CA alert and switching away and back to Proxy & SSH does not re-pop the toast.
  await app.press("toast-dismiss-cursor-ca-required");
  await app.wait(260);
  expect(app.shows("cursor-ca-required")).toBe(false);
  await app.press("settings-tab-general");
  expect(app.shows("cursor-proxy-card")).toBe(false);
  await app.press("settings-tab-proxy");
  expect(app.shows("cursor-proxy-card")).toBe(true);
  expect(app.shows("cursor-ca-required")).toBe(false);

  // Switching to another Settings tab and clicking cursor-toggle again returns to Proxy & SSH, reveals the CA card, and re-shows the alert.
  await app.press("settings-tab-general");
  expect(app.shows("cursor-proxy-card")).toBe(false);
  await app.press("cursor-toggle");
  expect(app.accessibility("settings-tab-proxy")?.checked).toBe("true");
  expect(app.shows("cursor-ca-required")).toBe(true);
  expect(app.layout("cursor-proxy-card")).toMatchObject({ hidden: false, clipped: false });
});

test("Cursor app detection does not imply an editor connection and is hidden when disabled", async () => {
  for (const [state, label] of [
    ["running", "Cursor is running"],
    ["stopped", "Cursor is not running"],
    ["multiple", "Multiple Cursor instances"],
  ] as const) {
    const app = await desktop({ "fixture.cursorAppState": state });
    expect(app.shows("cursor-app-status")).toBe(false);
    await app.press("cursor-toggle");
    expect(app.accessibility("cursor-app-status")?.name).toBe(label);
    expect(app.accessibility("cursor-editor-status")).toMatchObject(pendingVerification);
    await app.press("cursor-toggle");
    expect(app.shows("cursor-app-status")).toBe(false);
  }
});

test("the proxy verification and unsupported mode remain distinct at minimum width in all languages", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.observed": "editor", "fixture.unsupportedMode": "editor", "fixture.cursorAppState": "multiple" },
  });
  await app.press("nav-settings");
  for (const [locale, name, description] of [
    ["zh-CN", "已接入", "已通过本地代理解析并转发 Cursor 请求。"],
    ["en-US", observedLocally.name, observedLocally.description],
  ]) {
    await app.press(`settings-language-${locale}`);
    expect(app.accessibility("cursor-editor-status")).toMatchObject({ name, description });
    for (const selector of ["cursor-toggle", "cursor-editor-status", "cursor-editor-status-mode", "cursor-app-status", "status-model", "status-theme"]) {
      const bounds = app.layout(selector)!;
      expect(bounds).toMatchObject({ hidden: false, clipped: false });
      expect(bounds.width).toBeGreaterThan(0);
      expect(bounds.x + bounds.width).toBeLessThanOrEqual(820);
    }
  }
});

test("re-enabling Cursor takeover clears the previous observation back to pending", async () => {
  const app = await desktop({ "fixture.observed": "editor" });
  expect(app.accessibility("cursor-editor-status")).toMatchObject(observedLocally);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  expect(app.accessibility("cursor-editor-status")?.description).toBe(inferenceScope);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-editor-status")).toMatchObject(pendingVerification);
});

test("an unsupported mode warns alongside the editor proxy status", async () => {
  const message = "This mode does not support local inference.";
  const app = await desktop({ "fixture.observed": "editor", "fixture.unsupportedMode": "editor" });
  expect(app.accessibility("cursor-editor-status")).toMatchObject(observedLocally);
  expect(app.accessibility("cursor-editor-status-mode")?.name).toBe(message);
  expect(app.shows("cursor-agents-status")).toBe(false);
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.accessibility("cursor-editor-status-mode")?.name).toBe(message);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  expect(app.shows("cursor-editor-status-mode")).toBe(false);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-editor-status")).toMatchObject(pendingVerification);
  expect(app.shows("cursor-editor-status-mode")).toBe(false);
});

test("a pending or failed switch operation never changes the reported state", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {}, storage: { "fixture.cursorFailure": "yes" },
  });
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.disabled).toBe(true);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  await app.wait(1100);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.accessibility("cursor-toggle")?.disabled).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
});

test("notifications during a read update filtered calls; closing suspends reads until reopen", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {}, storage: { "fixture.live": "yes" },
  });
  await app.press("nav-calls");
  await app.type("calls-search", "background");
  await app.press("calls-filter-completed");
  expect(app.texts()).toContain("No matching requests");
  await app.wait(550);
  expect(app.storage()["fixture.reads"]).toBe("2");
  await app.wait(400);
  expect(app.storage()["fixture.reads"]).toBe("2");
  await app.wait(250);
  expect(app.storage()["fixture.reads"]).toBe("3");
  expect(app.value("calls-search")).toBe("background");
  expect(app.texts()).toContain("background-model");
  expect(app.texts()).not.toContain("alpha-1");
  expect(app.accessibility("cursor-editor-status")).toMatchObject(observedLocally);
  expect(app.shows("cursor-agents-status")).toBe(false);
  await app.window("main").pressClose();
  await app.wait(1000);
  expect(app.storage()["fixture.listeners"]).toBe("0");
  expect(app.storage()["fixture.reads"]).toBe("3");
  await app.reopen();
  expect(app.storage()["fixture.listeners"]).toBe("1");
  expect(app.storage()["fixture.reads"]).toBe("4");
  expect(app.accessibility("cursor-editor-status")).toMatchObject(observedLocally);
  expect(app.shows("cursor-agents-status")).toBe(false);
  await app.quitRequest();
  expect(app.storage()["fixture.listeners"]).toBe("0");
});

test("background reads do not block stopping inference or restore stale status", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {}, storage: { "fixture.live": "yes" },
  });
  await app.wait(550);
  expect(app.accessibility("refresh")?.disabled).toBe(true);
  expect(app.accessibility("cursor-toggle")?.disabled).toBe(false);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  await app.wait(1600);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  expect(app.shows("cursor-editor-status-mode")).toBe(false);
});

test("a notification during a failed write still refreshes without clearing the error", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {},
    storage: { "fixture.live": "yes", "fixture.cursorFailure": "yes" },
  });
  await app.press("cursor-toggle");
  await app.wait(950);
  expect(app.storage()["fixture.reads"]).toBe("1");
  await app.wait(100);
  expect(app.shows("desktop-error")).toBe(true);
  await app.wait(650);
  expect(app.accessibility("cursor-editor-status")).toMatchObject(observedLocally);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.shows("cursor-agents-status")).toBe(false);
  expect(app.shows("desktop-error")).toBe(true);
});

test("closing and reopening preserves an in-flight test until it finishes", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.window("main").pressClose();
  expect(app.quit()).toBe(false);
  expect(app.storage()["fixture.shutdown"]).toBeUndefined();
  await app.reopen();
  await app.press("nav-models");
  expect(app.shows("models-stop-alpha")).toBe(true);
  expect(app.shows("models-test-status-alpha >> text:Testing…")).toBe(true);
  await app.wait(2100);
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["alpha"]));
  await app.quitRequest();
  expect(app.storage()["fixture.shutdown"]).toBe("done");
  expect(app.quit()).toBe(true);
});

test("the request log shows the active test separately from Cursor and stopping only cancels this test", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.press("nav-calls");
  await app.press("calls-filter-running");
  expect(app.texts().join(" ")).toContain("Model test");
  expect(app.texts().join(" ")).toContain("BYOK");
  expect(app.texts().join(" ")).not.toContain("Cursor inference");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("overview-view-calls");
  expect(app.texts().join(" ")).toContain("Cursor inference");
  expect(app.texts().join(" ")).toContain("Model test");
  await app.press("nav-models");
  await app.press("models-stop-alpha");
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "Canceled" });
  await app.press("nav-calls");
  await app.press("calls-filter-running");
  expect(app.texts()).toContain("local-3");
  expect(app.texts().join(" ")).not.toContain("Model test");
  await app.press("calls-filter-cancelled");
  expect(app.texts().join(" ")).toContain("Model test");
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.wait(2100);
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["alpha", "alpha"]));
});

test("model writes are disabled during a test and enabled again when it finishes", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {}, storage: { "fixture.slow": "yes" },
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  expect(app.accessibility("refresh")?.disabled).toBe(true);
  expect(app.accessibility("models-batch-test")?.disabled).toBe(true);
  expect(app.accessibility("models-add")?.disabled).toBe(true);
  expect(app.accessibility("models-set-default-beta")?.disabled).toBe(true);
  await app.wait(2100);
  expect(app.accessibility("refresh")?.disabled).toBe(false);
  expect(app.accessibility("models-batch-test")?.disabled).toBe(false);
  expect(app.accessibility("models-add")?.disabled).toBe(false);
  expect(app.accessibility("models-set-default-beta")?.disabled).toBe(false);
  await app.press("models-set-default-beta");
  expect(app.shows("models-default-beta")).toBe(true);
});

test("a failed model test is not reported as cancelled", async () => {
  const app = await desktop({ "fixture.failed": "yes" });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "Failed" });
  expect(app.shows("models-stop-alpha")).toBe(false);
  await app.press("models-test-status-alpha");
  expect(app.accessibility("model-test-status")?.name).toBe("Test failed");
  expect(app.shows("model-test-cancelled")).toBe(false);
});

test("when enabled models exist without a default, one is automatically selected", async () => {
  const app = await desktop({ "fixture.noDefault": "yes" });
  await app.press("nav-models");
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.shows("models-no-default")).toBe(false);
  await app.press("models-set-default-beta");
  expect(app.shows("models-default-beta")).toBe(true);
  expect(app.shows("models-default-alpha")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("calls without an outcome or reported usage do not show a failure rate or a zero cost", async () => {
  const app = await desktop({ "fixture.unknownUsage": "yes" });
  for (const status of ["cancelled", "interrupted", "running"]) {
    expect(app.shows(`overview-calls-${status}`)).toBe(true);
  }
  expect(app.shows("overview-calls-error")).toBe(false);
  expect(app.texts()).toContain("No total available");
  expect(app.texts()).toContain("Prompt —");
  expect(app.texts()).not.toContain("$0.00");
  expect(app.texts()).not.toContain("0.0% success");
  await app.press("overview-calls-interrupted");
  expect(app.accessibility("calls-filter-interrupted")?.selected).toBe(true);
  expect(app.texts()).toContain("alpha-1");
  expect(app.texts()).not.toContain("beta-2");
  expect(app.texts()).not.toContain("local-3");
  await app.press("nav-overview");
  await app.press("overview-calls-cancelled");
  expect(app.texts()).toContain("beta-2");
  expect(app.texts()).not.toContain("alpha-1");
});

test("overview status links reset only the query and page; tabs and reopening retain filters", async () => {
  const app = await desktop({ "fixture.history": "203" });
  const query = () => JSON.parse(app.storage()["fixture.callQuery"]);
  await app.press("range-week");
  await app.press("overview-calls-error");
  expect(app.accessibility("calls-filter-error")?.selected).toBe(true);
  await app.press("calls-page-size");
  await app.press("50 per page");
  await app.type("calls-search", "Session-");
  await app.waitFor("1–50 of 67");
  await app.press("Next page");
  await app.press("nav-overview");
  expect(app.accessibility("range-week")?.selected).toBe(true);
  await app.press("nav-calls");
  expect(app.value("calls-search")).toBe("Session-");
  expect(app.texts()).toContain("51–67 of 67");
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.accessibility("range-week")?.selected).toBe(true);
  await app.press("nav-calls");
  expect(query()).toMatchObject({ status: "error", page: 2, pageSize: 50, search: "session-" });
  for (const status of ["running", "completed", "all"]) {
    await app.press("nav-overview");
    await app.press(status === "all" ? "overview-view-calls" : `overview-calls-${status}`);
    expect(query()).toMatchObject({ status, page: 1, pageSize: 50, search: "" });
    expect(app.accessibility(`calls-filter-${status}`)?.selected).toBe(true);
  }
});

test("overview opens the request log, where status and session filters combine and reset", async () => {
  const app = await desktop();
  expect(app.texts()).toContain("50.0% success");
  expect(app.texts()).toContain("1.4K");
  expect(app.texts()).toContain("Prompt 1.3K");
  expect(app.texts()).toContain("5.0%");
  expect(app.texts()).toContain("$0.18");
  await app.press("overview-view-calls");
  await app.press("calls-filter-error");
  expect(app.texts()).toContain("beta-2");
  expect(app.texts()).not.toContain("alpha-1");
  await app.type("calls-search", " THREAD-A ");
  await app.waitFor("No matching requests");
  await app.press("calls-filter-all");
  expect(app.texts()).toContain("alpha-1");
  expect(app.texts()).not.toContain("beta-2");
  await app.press("calls-filter-error");
  await app.press("calls-reset");
  expect(app.value("calls-search")).toBe("");
  expect(app.shows("calls-scope")).toBe(false);
  expect(app.texts()).toContain("alpha-1");
  expect(app.texts()).toContain("beta-2");
});

test("request status shows the send stage and evidence-based retry guidance", async () => {
  for (const [id, message, advice, missing] of [
    ["one", "The provider responded. The response may be an error and does not imply success.", undefined, false],
    ["two", "The request failed before it was sent to the provider.", "Fix the configuration, then retry manually.", false],
    ["three", "Sending started, but no response was recorded. The provider may have received the request.", "Wait for this request to finish; don’t resend it.", false],
    ["one", "The record does not show whether the request was sent or a response was received.", "Check with the provider before retrying; a duplicate charge is possible.", true],
  ] as const) {
    const app = await desktop(missing ? { "fixture.unknownUsage": "yes" } : undefined);
    await app.press("nav-calls");
    await app.press(`call-status-${id}`);
    expect(app.texts()).toContain(message);
    expect(app.accessibility("call-send-caution")?.name).toBe(advice);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("a provider error can have a response without being a successful test", async () => {
  const app = await desktop({ "fixture.failed": "yes" });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.press("nav-calls");
  await app.press("calls-filter-error");
  await app.press("call-status-test-1");
  expect(app.accessibility("call-http")?.name).toBe("503");
  expect(app.accessibility("call-first-text")?.name).toBe("—");
  expect(app.texts()).toContain("The provider responded. The response may be an error and does not imply success.");
  expect(app.accessibility("call-send-caution")?.name).toBe("Check with the provider before retrying; a duplicate charge is possible.");
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["alpha"]));
});

test("call details distinguish same-name targets and unknown response metadata in a small window", async () => {
  for (const [locale, firstText] of [["zh-CN", "首字耗时"], ["en-US", "Time to first text"]]) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, storage: { "fixture.windowCalls": "yes" },
    });
    await app.press("overview-view-calls");
    const details = (field: string) => app.accessibility(`call-${field}`)?.name;
    const query = app.storage()["fixture.callQuery"];
    await app.press("call-status-one");
    expect(app.texts()).toContain(firstText);
    expect(details("requested")).toBe("alpha-1");
    expect(details("reported")).toBe("alpha-1-2026-12-15");
    expect(details("destination")).toBe("north.invalid:8443");
    expect(details("protocol")).toBe("OpenAI Chat");
    expect(details("first-text")).toBe("0 ms");
    expect(details("duration")).toBe("1.2 s");
    expect(details("http")).toBe("200");
    await app.keyboard.press("escape");
    expect(app.shows("call-reported")).toBe(false);
    await app.press("call-status-sample-0");
    expect(details("requested")).toBe("alpha-1");
    expect(details("reported")).toBe(`alias-${"long-".repeat(20)}snapshot`);
    expect(details("destination")).toBe("west.invalid");
    expect(details("protocol")).toBe("OpenAI Responses");
    expect(details("first-text")).toBe("13 ms");
    await app.keyboard.press("escape");
    await app.press("call-status-three");
    for (const name of ["reported", "first-text", "duration", "http", "destination"]) {
      expect(details(name)).toBe("—");
    }
    for (const name of ["send-phase", "send-caution", "requested", "reported", "destination", "protocol", "http", "first-text", "duration", "estimated-cost"]) {
      expect(app.layout(`call-${name}`)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.storage()["fixture.callQuery"]).toBe(query);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("send attempts load on demand, preserve distinct destinations, and fit a small window in every language", async () => {
  for (const [locale, title, first, responded] of [
    ["zh-CN", "发送尝试", "第 1 次尝试", "已收到响应，请查看上方结果"],
    ["en-US", "Send attempts", "Attempt 1", "Response received, check the result above"],
  ]) {
    const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale });
    await app.press("overview-view-calls");
    const query = app.storage()["fixture.callQuery"];
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    await app.press("call-status-one");
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    expect(app.texts()).toContain(title);
    await app.press("call-tab-attempts");
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.texts()).toContain(first);
    expect(app.accessibility("attempt-1-destination")?.name).toBe("unavailable.invalid");
    expect(app.accessibility("attempt-1-sent")?.name).toBe("—");
    expect(app.accessibility("attempt-1-response")?.name).toBe("—");
    expect(app.accessibility("attempt-1-duration")?.name).toBe("0 ms");
    expect(app.layout("call-attempts-list")).toMatchObject({ hidden: false, clipped: false });
    const bar = locale === "zh-CN" ? `${title}滚动条` : `${title} scrollbar`;
    expect(app.viewStyle(`label:${bar}`)?.effectiveOpacity).toBe(1);
    await app.scroll("call-attempts-list", 280);
    expect(app.texts()).toContain(responded);
    expect(app.accessibility("attempt-2-destination")?.name).toBe("north.invalid:8443");
    expect(app.accessibility("attempt-2-http")?.name).toBe("200");
    expect(app.accessibility("attempt-2-duration")?.name).toBe("1.2 s");
    for (const field of ["sent", "response", "finished", "http", "duration"]) {
      expect(app.layout(`attempt-2-${field}`)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.keyboard.press("escape");
    expect(app.shows("call-attempts-list")).toBe(false);
    await app.press("call-status-one");
    expect(app.shows("call-requested")).toBe(true);
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.storage()["fixture.callQuery"]).toBe(query);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("refreshing the same call keeps the expanded attempt and scroll position during and after the read", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: {
      "fixture.slow": "yes", "fixture.slowAttempts": "test-1",
      "fixture.attempts.test-1": JSON.stringify([
        { id: "first", number: 1, status: "error", sendState: "failed_before_send", modelId: "alpha-1", protocol: "openai-chat" },
        { id: "second", number: 2, status: "running", sendState: "send_started", modelId: "alpha-1", protocol: "openai-chat" },
      ]),
    },
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.press("nav-calls");
  await app.press("call-status-test-1");
  await app.press("call-tab-attempts");
  expect(app.accessibility("call-attempts-context")?.name).toBe("alpha-1 · In progress");
  expect(app.shows("call-attempts-loading")).toBe(true);
  await app.wait(800);
  await app.scroll("call-attempts-list", 280);
  await app.press("attempt-2-usage");
  const offset = () => app.layout("attempt-2-usage")!.y - app.layout("call-attempts-list")!.y;
  const before = offset();
  const expectExpanded = () => {
    expect(app.accessibility("attempt-2-usage")?.expanded).toBe(true);
    expect(app.layout("attempt-2-total")).toMatchObject({ hidden: false, clipped: false });
    expect(offset()).toBe(before);
  };
  expectExpanded();
  await app.wait(1300);
  expect(app.accessibility("call-attempts-context")?.name).toBe("alpha-1 · Completed");
  expect(app.accessibility("call-attempts-context")?.busy).toBe(true);
  expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["test-1", "test-1"]));
  expectExpanded();
  await app.wait(800);
  expect(app.accessibility("call-attempts-context")?.busy).toBe(false);
  expectExpanded();
  await app.keyboard.press("escape");
  await app.press("call-status-one");
  await app.press("call-tab-attempts");
  expect(app.layout("attempt-1-destination")).toMatchObject({ hidden: false, clipped: false });
  await app.scroll("call-attempts-list", 280);
  expect(app.accessibility("attempt-2-usage")?.expanded).toBe(false);
});

test("a record without send attempts stays unknown and an active attempt keeps missing times unknown", async () => {
  const app = await desktop();
  await app.press("nav-calls");
  await app.press("call-status-two");
  await app.press("call-tab-attempts");
  expect(app.texts()).toContain("No send attempts were recorded. This does not establish whether a request was sent.");
  expect(app.shows("call-attempt-1")).toBe(false);
  await app.keyboard.press("escape");
  await app.press("call-status-three");
  await app.press("call-tab-attempts");
  expect(app.texts()).toContain("Sending started, response unrecorded");
  expect(app.texts()).toContain("In progress");
  for (const field of ["destination", "response", "finished", "http", "duration"]) {
    expect(app.accessibility(`attempt-1-${field}`)?.name).toBe("—");
  }
  expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["two", "three"]));
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("send attempt loading errors can be retried without reloading the call page", async () => {
  const app = await desktop({ "fixture.attemptsFailure": "yes" });
  await app.press("nav-calls");
  const query = app.storage()["fixture.callQuery"];
  await app.press("call-status-one");
  await app.press("call-tab-attempts");
  expect(app.shows("call-attempts-error")).toBe(true);
  expect(app.shows("call-attempts-empty")).toBe(false);
  expect(app.shows("desktop-error")).toBe(false);
  await app.press("call-attempts-retry");
  expect(app.shows("call-attempts-list")).toBe(true);
  expect(app.shows("call-attempts-error")).toBe(false);
  expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one", "one"]));
  await app.press("call-tab-details");
  expect(app.accessibility("call-reported")?.name).toBe("alpha-1-2026-12-15");
  expect(app.storage()["fixture.callQuery"]).toBe(query);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("a late send attempt response never replaces another call or its empty result", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {}, storage: { "fixture.slowAttempts": "one" },
  });
  await app.press("nav-calls");
  await app.press("call-status-one");
  await app.press("call-tab-attempts");
  expect(app.shows("call-attempts-loading")).toBe(true);
  expect(app.shows("call-attempts-empty")).toBe(false);
  await app.keyboard.press("escape");
  await app.press("call-status-two");
  await app.press("call-tab-attempts");
  expect(app.accessibility("call-attempts-context")?.name).toBe("beta-2 · Failed");
  expect(app.shows("call-attempts-empty")).toBe(true);
  await app.wait(800);
  expect(app.shows("call-attempts-empty")).toBe(true);
  expect(app.shows("call-attempts-list")).toBe(false);
  expect(app.shows("attempt-2-http")).toBe(false);
  expect(app.accessibility("call-attempts-context")?.name).toBe("beta-2 · Failed");
  expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one", "two"]));
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("non-editor Cursor history remains searchable as Cursor inference", async () => {
  const app = await desktop({ "fixture.windowCalls": "yes" });
  await app.press("nav-calls");
  await app.type("calls-search", "shared");
  await app.waitFor("1–2 of 2");
  expect(app.texts().join(" ")).toContain(" · Cursor editor route");
  expect(app.texts().join(" ")).toContain(" · Cursor inference");
  expect(app.texts().join(" ")).not.toContain("Agents Window");
  await app.clear("calls-search");
  await app.type("calls-search", "EDITOR");
  await app.waitFor("1–1 of 1");
  expect(app.texts().join(" ")).toContain(" · Cursor editor route");
  expect(app.texts().join(" ")).not.toContain(" · Cursor inference");
  await app.clear("calls-search");
  await app.type("calls-search", "cursor inference");
  await app.waitFor("1–2 of 2");
  expect(app.texts().filter(text => text.endsWith(" · Cursor inference")).length).toBe(2);
  expect(app.texts().join(" ")).not.toContain(" · Cursor editor route");
  await app.clear("calls-search");
  await app.type("calls-search", "agents window");
  await app.waitFor("No matching requests");
});

test("request log pages through all history and filters before paging", async () => {
  const app = await desktop({ "fixture.history": "103" });
  const query = () => JSON.parse(app.storage()["fixture.callQuery"]);
  expect(app.storage()["fixture.callQuery"]).toBeUndefined();
  await app.press("overview-view-calls");
  expect(app.texts()).toContain("1–20 of 103");
  expect(app.enabled("Previous page")).toBe(false);
  expect(app.texts()).toContain("alpha-1");
  await app.scroll("calls-list", 900);
  await app.press("Next page");
  expect(app.texts()).toContain("21–40 of 103");
  expect(app.layout("text:model-21")).toMatchObject({ hidden: false, clipped: false });
  expect(app.texts()).not.toContain("alpha-1");
  await app.press("refresh");
  expect(query()).toMatchObject({ page: 2, pageSize: 20 });
  expect(app.texts()).toContain("model-21");
  await app.press("calls-pagination >> text:6");
  expect(app.texts()).toContain("101–103 of 103");
  expect(app.enabled("Next page")).toBe(false);
  expect(app.texts()).toContain("model-103");
  await app.press("Previous page");
  expect(app.texts()).toContain("81–100 of 103");
  await app.press("calls-filter-completed");
  expect(app.texts()).toContain("1–20 of 35");
  await app.press("Next page");
  await app.type("calls-search", " SESSION-103 ");
  await app.waitFor("model-103");
  expect(query()).toMatchObject({ status: "completed", search: "session-103", page: 1 });
  expect(app.texts()).toContain("1–1 of 1");
  expect(app.texts()).toContain("model-103");
  await app.press("calls-filter-running");
  expect(app.shows("calls-pagination")).toBe(false);
  await app.press("calls-reset");
  expect(app.texts()).toContain("1–20 of 103");
  await app.press("calls-page-size");
  await app.press("100 per page");
  await app.press("Next page");
  expect(app.texts()).toContain("101–103 of 103");
});

test("request log page size resets the page and controls fit the minimum window", async () => {
  for (const [locale, next, size, summary] of [
    ["zh-CN", "下一页", "50 条/页", "第 1–50 条，共 103 条"],
    ["en-US", "Next page", "50 per page", "1–50 of 103"],
  ]) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, storage: { "fixture.history": "103" },
    });
    await app.press("overview-view-calls");
    for (const selector of ["calls-range", "calls-page-size", "calls-pagination", next, "calls-search", "calls-scope", "calls-clear-scope"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press(next);
    await app.press("calls-page-size");
    await app.press(size);
    expect(app.texts()).toContain(summary);
    expect(app.texts()).toContain("alpha-1");
    expect(JSON.parse(app.storage()["fixture.callQuery"])).toMatchObject({ page: 1, pageSize: 50 });
  }
});

test("a slow request log page cannot overwrite a newer search", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {},
    storage: { "fixture.history": "41", "fixture.slowPage": "yes" },
  });
  await app.press("nav-calls");
  await app.press("Next page");
  expect(app.texts()).toContain("Loading requests…");
  expect(app.enabled("Next page")).toBe(false);
  expect(app.enabled("calls-page-size")).toBe(false);
  await app.type("calls-search", "model-41");
  expect(JSON.parse(app.storage()["fixture.callQuery"]).search).toBe("");
  await app.wait(600);
  expect(app.texts()).toContain("1–1 of 1");
  expect(app.texts()).toContain("model-41");
  expect(app.texts()).not.toContain("model-21");
});

test("request log moves back when the final running call on a page completes", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {},
    storage: { "fixture.history": "60", "fixture.slow": "yes" },
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.press("nav-calls");
  await app.press("calls-filter-running");
  await app.press("Next page");
  expect(app.texts()).toContain("21–21 of 21");
  expect(app.texts()).toContain("model-60");
  await app.wait(2100);
  expect(app.accessibility("calls-filter-running")?.selected).toBe(true);
  expect(app.texts()).toContain("1–20 of 20");
  expect(app.texts()).toContain("local-3");
  expect(app.enabled("Next page")).toBe(false);
  expect(app.enabled("Previous page")).toBe(false);
});

test("request log retries independently and distinguishes an empty history from a failed read", async () => {
  const app = await desktop({ "fixture.history": "0", "fixture.logFailed": "yes" });
  await app.press("nav-calls");
  expect(app.texts()).toContain("Could not load the request log");
  expect(app.shows("desktop-error")).toBe(false);
  await app.press("calls-retry");
  expect(app.texts()).toContain("No requests yet");
  expect(app.shows("calls-pagination")).toBe(false);
  expect(app.shows("calls-reset")).toBe(false);
});

test("model controls fit the smallest window in every language", async () => {
  for (const locale of ["zh-CN", "en-US"]) {
    const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale });
    await app.press("nav-models");
    for (const selector of ["models-search", "models-batch-test", "models-add", "channels-toggle-south", "channels-edit-south", "models-set-default-beta", "models-test-beta"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("models-test-beta");
    expect(app.layout("models-test-status-beta")).toMatchObject({ hidden: false, clipped: false });
    await app.press("models-add");
    expect(app.layout("channels-backdrop")).toMatchObject({ width: 820, height: 558 });
    expect(app.layout("channels-close")?.y).toBeGreaterThan(30);
    for (const selector of ["channels-close", "models-protocol-anthropic", "channels-fetch", "channels-manual", "models-save"]) {
      expect(app.layout(`role:dialog >> ${selector}`)).toMatchObject({ hidden: false, clipped: false });
    }
  }
});

test("unified channel and model table labels are visible in the smallest window", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "en-US" });
  await app.press("nav-models");
  expect(app.count("role:table")).toBe(1);
  for (const label of ["Channel / Model", "Host / Model ID", "Protocol / Default", "Actions"]) {
    expect(app.layout(`channels-header >> text:${label}`)).toMatchObject({ hidden: false, clipped: false });
  }
  for (const label of ["North", "1", "north.invalid", "OpenAI Chat", "Edit"]) {
    expect(app.layout(`channels-row-north >> text:${label}`)).toMatchObject({ hidden: false, clipped: false });
  }
  for (const label of ["Alpha", "200K", "alpha-1", "Default model", "Test"]) {
    expect(app.layout(`models-row-alpha >> text:${label}`)).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.layout("models-settings-alpha")).toMatchObject({ hidden: false, clipped: false });
});

test("each channel card owns an independently collapsible model list", async () => {
  const app = await desktop();
  await app.press("nav-models");
  for (const [channel, model] of [["north", "alpha"], ["south", "beta"]]) {
    expect(app.shows(`channels-table >> channels-row-${channel} >> channels-edit-${channel}`)).toBe(true);
    expect(app.shows(`channels-group-${channel} >> models-table-${channel} >> models-row-${model}`)).toBe(true);
    expect(app.accessibility(`channels-toggle-${channel}`)?.expanded).toBe(true);
  }
  await app.press("channels-toggle-north");
  await app.press("refresh");
  expect(app.accessibility("channels-toggle-north")?.expanded).toBe(false);
  expect(app.shows("models-table-north")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(true);
  await app.press("channels-toggle-north");
  expect(app.shows("models-table-north >> models-default-alpha")).toBe(true);
});

test("model setup opens above the filtered tables and dismissing discards only the draft", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("channels-toggle-north");
  await app.type("models-search", "beta");
  const row = app.layout("models-row-beta");
  expect(row).toMatchObject({ hidden: false, clipped: false });
  await app.press("models-add");
  expect(app.shows("role:dialog[Add channel] >> models-url")).toBe(true);
  expect(app.layout("models-row-beta")).toEqual(row);
  expect(app.value("models-search")).toBe("beta");
  await app.type("channels-name", "Draft");
  await app.press("channels-close");
  expect(app.shows("role:dialog")).toBe(false);
  await app.press("models-add");
  expect(app.value("channels-name")).toBe("");
  await app.press("channels-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("role:dialog")).toBe(false);
  await app.press("channels-edit-south");
  expect(app.shows("role:dialog[Edit channel] >> models-save")).toBe(true);
  await app.keyboard.press("escape");
  expect(app.shows("role:dialog")).toBe(false);
  expect(app.value("models-search")).toBe("beta");
  await app.press("models-clear");
  expect(app.accessibility("channels-toggle-north")?.expanded).toBe(false);
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(true);
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
});

test("an empty model list offers setup rather than filter recovery", async () => {
  const app = await desktop({ "fixture.empty": "yes" });
  expect(app.shows("overview-setup")).toBe(false);
  expect(app.shows("overview-composition")).toBe(true);
  await app.press("overview-add-model");
  expect(app.shows("models-empty")).toBe(true);
  expect(app.shows("models-no-results")).toBe(false);
  expect(app.shows("models-reset")).toBe(false);
  await app.press("models-add");
  expect(app.shows("channels-name")).toBe(true);
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
});

test("zero history overview still renders charts while Models allows adding and testing without auto-sending", async () => {
  const app = await desktop({ "fixture.empty": "yes", "fixture.history": "0" });
  expect(app.shows("overview-setup")).toBe(false);
  expect(app.shows("overview-metrics")).toBe(true);
  expect(app.shows("overview-composition")).toBe(true);
  await app.press("overview-add-model");
  expect(app.accessibility("nav-models")?.selected).toBe(true);
  await app.press("models-add");
  expect(app.shows("channels-name")).toBe(true);
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  await app.type("models-url", "https://example.invalid/v1");
  await app.type("models-api-key", "fixture-only");
  await app.press("channels-manual");
  await app.type("channels-manual-id", "first-model");
  await app.press("channels-manual-add");
  await app.press("models-save");
  expect(app.shows("models-test-channel-1-first-model")).toBe(true);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.press("models-test-channel-1-first-model");
  expect(app.accessibility("models-test-status-channel-1-first-model")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["channel-1-first-model"]));
  await app.press("nav-overview");
  expect(app.shows("overview-composition")).toBe(true);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
});

test("first use auto-selects a default and keeps channels editable when all models are disabled", async () => {
  const app = await desktop({ "fixture.history": "0", "fixture.noDefault": "yes" });
  expect(app.shows("overview-setup")).toBe(false);
  expect(app.shows("overview-composition")).toBe(true);
  await app.press("nav-models");
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  for (const [channel, model] of [["north", "alpha-1"], ["south", "beta-2"]]) {
    await app.press(`channels-edit-${channel}`);
    await app.press(`channels-model-${model}`);
    await app.press("models-save");
  }
  expect(app.shows("channels-edit-north")).toBe(true);
  expect(app.shows("channels-name")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("channels stay editable when all their models are disabled", async () => {
  const app = await desktop({ "fixture.noDefault": "yes" });
  await app.press("nav-models");
  for (const [channel, rowId, model] of [["north", "alpha", "alpha-1"], ["south", "beta", "beta-2"]]) {
    await app.press(`channels-edit-${channel}`);
    await app.press(`channels-model-${model}`);
    await app.press("models-save");
    expect(app.shows(`models-table-${channel} >> models-row-${rowId}`)).toBe(true);
    expect(app.accessibility(`models-enable-${rowId}`)?.checked).toBe("false");
    expect(app.shows(`models-muted-${rowId}`)).toBe(true);
  }
  expect(app.shows("models-empty")).toBe(false);
  expect(app.shows("models-search")).toBe(true);
  await app.press("channels-toggle-south");
  await app.press("channels-edit-south");
  await app.press("channels-model-beta-2");
  await app.press("models-save");
  expect(app.shows("models-table-south >> models-row-beta")).toBe(true);
  expect(app.accessibility("models-enable-beta")?.checked).toBe("true");
  expect(app.shows("models-muted-beta")).toBe(false);
});

test("model search reveals matches under their channel and restores collapsed tables when cleared", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("channels-toggle-south");
  await app.type("models-search", " BETA-2 ");
  expect(app.shows("channels-group-south >> models-row-beta")).toBe(true);
  expect(app.shows("channels-row-north")).toBe(false);
  expect(app.shows("models-no-default")).toBe(false);
  await app.press("refresh");
  expect(app.value("models-search")).toBe(" BETA-2 ");
  expect(app.shows("models-row-beta")).toBe(true);
  await app.press("models-clear");
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.accessibility("channels-toggle-south")?.expanded).toBe(false);
  await app.type("models-search", "no-match");
  expect(app.shows("models-no-results")).toBe(true);
  expect(app.shows("models-empty")).toBe(false);
  await app.press("models-reset");
  expect(app.value("models-search")).toBe("");
  expect(app.shows("models-row-beta")).toBe(false);
  await app.type("models-search", "openai CHAT");
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-row-beta")).toBe(false);
  await app.press("models-clear");
  await app.type("models-search", "sOuTh.invalid");
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(true);
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("testing a non-default model runs inline without changing the default", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("models-test-beta");
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["beta"]));
  expect(app.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.shows("models-default-beta")).toBe(false);
});

test("a model test can still be stopped after collapsing its channel and reopening", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 640, locale: "en-US", clock: {},
    storage: { "fixture.noDefault": "yes", "fixture.slow": "yes" },
  });
  await app.press("nav-models");
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("models-test-beta");
  expect(app.shows("models-stop-beta")).toBe(true);
  await app.press("channels-toggle-south");
  expect(app.shows("models-row-beta")).toBe(false);
  for (const selector of ["models-add", "models-batch-test", "channels-edit-north"]) {
    expect(app.accessibility(selector)?.disabled).toBe(true);
  }
  expect(app.accessibility("models-test-alpha")?.disabled).toBe(false);
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-models");
  await app.press("channels-toggle-south");
  expect(app.shows("models-stop-beta")).toBe(true);
  await app.press("models-stop-beta");
  expect(app.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "Canceled" });
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["beta"]));
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.accessibility("models-test-alpha")?.disabled).toBe(false);
});

test("retrying a failed model test runs inline again", async () => {
  const app = await desktop({ "fixture.failed": "yes" });
  await app.press("nav-models");
  await app.press("models-test-beta");
  expect(app.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "Failed" });
  expect(app.shows("models-stop-beta")).toBe(false);
  await app.press("models-test-beta");
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["beta", "beta"]));
});

test("failed channel writes preserve the default and selection until cancellation", async () => {
  const app = await desktop({ "fixture.modelWriteFailure": "yes" });
  await app.press("nav-models");
  await app.press("models-set-default-beta");
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(app.shows("models-default-beta")).toBe(false);
  await app.press("refresh");
  await app.type("models-search", "alpha");
  await app.press("models-add");
  await app.type("channels-name", "East");
  await app.type("models-url", "https://example.invalid");
  await app.type("models-api-key", "fixture-only");
  await app.press("channels-fetch");
  await app.press("channels-model-gamma-3");
  await app.press("models-save");
  expect(app.shows("role:dialog >> channels-save-error")).toBe(true);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.value("channels-name")).toBe("East");
  expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("true");
  expect(app.accessibility("models-save")?.disabled).toBe(false);
  await app.press("models-cancel");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.value("models-search")).toBe("alpha");
  await app.press("models-add");
  expect(app.shows("channels-save-error")).toBe(false);
  expect(app.value("models-api-key")).toBe("");
  expect(app.value("channels-name")).toBe("");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("a failed channel save survives closing the window without replaying the write", async () => {
  for (const reopenEarly of [false, true]) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
      storage: { "fixture.slowChannelWrite": "yes", "fixture.modelWriteFailure": "yes" },
    });
    await app.press("nav-models");
    await app.press("channels-edit-south");
    await app.press("channels-model-beta-2");
    await app.press("models-save");
    for (const selector of ["models-save", "models-cancel", "channels-close"]) expect(app.enabled(selector)).toBe(false);
    await app.window("main").pressClose();
    if (reopenEarly) await app.reopen();
    await app.wait(800);
    if (!reopenEarly) await app.reopen();
    expect(app.shows("desktop-error")).toBe(true);
    expect(app.texts().join(" ")).not.toContain("fixture save failure");
    expect(app.shows("role:dialog")).toBe(false);
    await app.press("refresh");
    expect(app.shows("desktop-error")).toBe(false);
    await app.press("nav-models");
    expect(app.shows("models-row-beta")).toBe(true);
    expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south"]);
  }
});

test("a single channel lookup lets users select multiple models across searches and save once", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.type("models-search", "beta");
  await app.press("models-add");
  await app.type("models-url", "https://example.invalid/v1");
  await app.press("models-protocol-openai-responses");
  await app.type("models-api-key", "fixture-only");
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  await app.press("channels-fetch");
  await app.type("channels-search", "gAmMa");
  expect(app.shows("channels-model-delta-4")).toBe(false);
  await app.press("channels-model-gamma-3");
  await app.clear("channels-search");
  await app.press("channels-model-delta-4");
  await app.press("models-save");
  expect(app.shows("models-save")).toBe(false);
  expect(app.value("models-search")).toBe("");
  expect(app.shows("models-table-channel-3 >> models-row-channel-3-gamma-3")).toBe(true);
  expect(app.shows("models-table-channel-3 >> models-row-channel-3-delta-4")).toBe(true);
  expect(app.shows("models-table-channel-3 >> models-row-beta")).toBe(false);
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.type("models-search", "openai responses");
  expect(app.shows("models-row-channel-3-gamma-3")).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.storage()["fixture.discoveries"]).toBe(JSON.stringify([""]));
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("the same upstream model in two channels can be disabled and reselected independently", async () => {
  const app = await desktop();
  await app.press("nav-models");
  for (const id of ["north", "south"]) {
    await app.press(`channels-edit-${id}`);
    expect(app.value("models-api-key")).toBe(`fixture-${id}-key`);
    expect(app.accessibility("models-api-key-toggle")?.name).toBe("Show API key");
    await app.press("models-api-key-toggle");
    expect(app.accessibility("models-api-key-toggle")?.name).toBe("Hide API key");
    await app.press("models-api-key-toggle");
    expect(app.accessibility("models-api-key-toggle")?.name).toBe("Show API key");
    if (id === "north") {
      expect(app.accessibility("channels-model-alpha-1")?.checked).toBe("true");
      expect(app.accessibility("channels-model-alpha-1")?.disabled).toBe(false);
    }
    await app.press("channels-fetch");
    await app.press("channels-model-gamma-3");
    await app.press("models-save");
  }
  await app.type("models-search", "gamma");
  expect(app.shows("models-table-north >> models-row-north-gamma-3")).toBe(true);
  expect(app.shows("models-table-south >> models-row-south-gamma-3")).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(false);
  await app.press("models-clear");
  await app.type("models-search", "sOuTh");
  expect(app.shows("models-table-south >> models-row-beta")).toBe(true);
  expect(app.shows("models-table-south >> models-row-south-gamma-3")).toBe(true);
  expect(app.shows("channels-row-north")).toBe(false);
  await app.press("channels-edit-south");
  await app.press("channels-model-gamma-3");
  await app.press("models-save");
  expect(app.value("models-search")).toBe("");
  expect(app.shows("models-row-south-gamma-3")).toBe(true);
  expect(app.accessibility("models-enable-south-gamma-3")?.checked).toBe("false");
  expect(app.shows("models-muted-south-gamma-3")).toBe(true);
  expect(app.shows("models-row-north-gamma-3")).toBe(true);
  expect(app.accessibility("models-enable-north-gamma-3")?.checked).toBe("true");
  expect(app.shows("models-muted-north-gamma-3")).toBe(false);
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("channels-edit-south");
  expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("false");
  await app.press("channels-model-gamma-3");
  await app.press("models-save");
  expect(app.shows("models-row-south-gamma-3")).toBe(true);
  expect(app.accessibility("models-enable-south-gamma-3")?.checked).toBe("true");
  expect(app.shows("models-muted-south-gamma-3")).toBe(false);
  expect(app.storage()["fixture.discoveries"]).toBe(JSON.stringify(["north", "south"]));
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("changing the channel URL invalidates credentials before a new lookup", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("channels-edit-south");
  await app.type("models-api-key", "fixture-only");
  await app.clear("models-url");
  await app.type("models-url", "not-a-url");
  expect(app.value("models-api-key")).toBe("");
  await app.type("models-api-key", "fixture-only");
  if (!app.accessibility("channels-fetch")?.disabled) {
    await app.press("channels-fetch");
    expect(app.shows("models-error")).toBe(true);
  }
  await app.clear("models-url");
  await app.type("models-url", "https://different.invalid");
  expect(app.value("models-api-key")).toBe("");
  if (!app.accessibility("channels-fetch")?.disabled) {
    await app.press("channels-fetch");
    expect(app.shows("models-error")).toBe(true);
  }
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  await app.type("models-api-key", "fixture-only");
  await app.press("channels-fetch");
  expect(app.storage()["fixture.discoveries"]).toBe(JSON.stringify(["south"]));
  await app.press("models-cancel");
  await app.press("channels-edit-south");
  expect(app.value("models-url")).toBe("https://south.invalid");
  expect(app.value("models-api-key")).toBe("fixture-south-key");
  expect(app.accessibility("channels-key-note")?.name).not.toContain("Leave blank to keep");
  // Editing the path on the same host or switching protocol keeps the saved API key intact.
  await app.type("models-url", "/api/v4");
  expect(app.value("models-api-key")).toBe("fixture-south-key");
  expect(app.accessibility("channels-key-note")?.name).not.toContain("Enter the API key");
  await app.press("models-protocol-openai-chat");
  expect(app.value("models-api-key")).toBe("fixture-south-key");
  expect(app.accessibility("channels-key-note")?.name).not.toContain("Enter the API key");
});

test("typing API key before URL on a new channel preserves the API key and key load failures surface guidance", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("models-add");
  await app.type("models-api-key", "new-channel-secret");
  await app.type("models-url", "https://example.invalid/v1");
  expect(app.value("models-api-key")).toBe("new-channel-secret");
  await app.press("channels-fetch");
  expect(app.storage()["fixture.discoveries"]).toBe(JSON.stringify([""]));
  await app.press("models-cancel");

  const slowKey = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {},
    storage: { "fixture.slowKeyRead": "yes" },
  });
  await slowKey.press("nav-models");
  await slowKey.press("channels-edit-south");
  expect(slowKey.enabled("models-api-key")).toBe(false);
  expect(slowKey.enabled("models-api-key-label")).toBe(false);
  expect(slowKey.enabled("models-api-key-toggle")).toBe(false);
  expect(slowKey.enabled("channels-fetch")).toBe(false);
  expect(slowKey.enabled("models-save")).toBe(false);
  await slowKey.wait(450);
  expect(slowKey.value("models-api-key")).toBe("fixture-south-key");
  expect(slowKey.enabled("models-api-key")).toBe(true);
  expect(slowKey.enabled("models-api-key-label")).toBe(true);
  expect(slowKey.enabled("models-api-key-toggle")).toBe(true);
  expect(slowKey.enabled("channels-fetch")).toBe(true);
  expect(slowKey.enabled("models-save")).toBe(true);

  const keyFailed = await desktop({ "fixture.keyError": "credentials unavailable" });
  await keyFailed.press("nav-models");
  await keyFailed.press("channels-edit-south");
  expect(keyFailed.value("models-api-key")).toBe("");
  expect(keyFailed.shows("channels-key-error")).toBe(true);
  expect(keyFailed.accessibility("channels-key-error")?.name).toContain("Credentials unavailable");
  expect(keyFailed.accessibility("channels-key-note")?.name).not.toContain("Leave blank to keep");

  // Clicking Add key, toggling enabled, or typing and clearing clears the load toast
  // without making the undecrypted saved key reusable.
  await keyFailed.press("channels-key-add");
  expect(keyFailed.shows("channels-key-error")).toBe(false);
  await keyFailed.press("models-api-key-enabled-0");
  await keyFailed.press("models-api-key-enabled-0");
  await keyFailed.type("models-api-key", "temp-key");
  await keyFailed.clear("models-api-key");
  await keyFailed.press("models-api-key-remove-1");
  expect(keyFailed.accessibility("channels-key-note")?.name).not.toContain("Leave blank to keep");
  await keyFailed.press("models-save");
  expect(keyFailed.shows("models-error")).toBe(true);
  expect(keyFailed.accessibility("models-error")?.name).toBe("Enter an API key.");
  expect(keyFailed.storage()["fixture.channelWrites"]).toBeUndefined();
  await keyFailed.press("channels-fetch");
  expect(keyFailed.shows("models-error")).toBe(true);
  expect(keyFailed.storage()["fixture.discoveries"]).toBeUndefined();
  await keyFailed.type("models-api-key", "sk-replacement");
  await keyFailed.press("models-save");
  expect(keyFailed.shows("models-save")).toBe(false);
  expect(JSON.parse(keyFailed.storage()["fixture.channelWrites"])).toEqual(["south"]);
});

test("channel forms reject complete model and inference endpoint URLs", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("models-add");
  for (const url of [
    "https://provider.invalid/v1/models",
    "https://provider.invalid/api/models/",
    "https://provider.invalid/v1/completions/",
    "https://provider.invalid/v1/chat/completions",
    "https://provider.invalid/v1/responses",
    "https://provider.invalid/api/anthropic/v1/messages/",
  ]) {
    await app.clear("models-url");
    await app.type("models-url", url);
    await app.type("models-api-key", "fixture-only");
    await app.press("channels-fetch");
    expect(app.shows("models-error")).toBe(true);
    expect(app.texts()).toContain("Enter the service base URL, not a complete models or inference endpoint.");
    await app.press("models-save");
    expect(app.shows("models-save")).toBe(true);
  }
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();

  await app.clear("models-url");
  await app.type("models-url", "https://provider.invalid/api/paas/v4/");
  await app.type("models-api-key", "fixture-only");
  await app.press("channels-fetch");
  expect(app.storage()["fixture.discoveries"]).toBe(JSON.stringify([""]));
  await app.press("channels-model-gamma-3");
  await app.press("models-save");
  expect(app.shows("models-row-channel-3-gamma-3")).toBe(true);
});

test("a failed directory lookup keeps saved selections and allows manual model IDs", async () => {
  const app = await desktop({ "fixture.discoveryFailure": "yes" });
  await app.press("nav-models");
  await app.press("channels-edit-south");
  await app.press("channels-fetch");
  expect(app.shows("channels-fetch-error")).toBe(true);
  expect(app.accessibility("channels-model-beta-2")?.checked).toBe("true");
  await app.press("channels-manual");
  await app.type("channels-manual-id", "custom-5");
  await app.press("channels-manual-add");
  await app.press("models-save");
  expect(app.shows("models-row-south-custom-5")).toBe(true);
  expect(app.shows("models-row-beta")).toBe(true);
  expect(app.storage()["fixture.discoveries"]).toBe(JSON.stringify(["south"]));
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("language and appearance changes persist across desktop launches", async () => {
  const app = await desktop();
  await app.press("nav-settings");
  await app.press("settings-language-zh-CN");
  await app.press("settings-theme-dark");
  expect(app.texts()).toContain("界面语言");
  expect(app.storage()).toMatchObject({ "settings.language": "zh-CN", "settings.theme": "dark" });
  const restored = await desktop(app.storage());
  await restored.press("nav-settings");
  expect(restored.texts()).toContain("界面语言");
  expect(restored.accessibility("settings-theme-dark")?.checked).toBe("true");
});

test("testing the new default model runs inline and sends exactly once", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("models-set-default-beta");
  expect(app.shows("models-default-beta")).toBe(true);
  expect(app.shows("models-default-alpha")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.press("models-test-beta");
  expect(app.accessibility("models-test-status-beta")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["beta"]));
  expect(app.requests()).toHaveLength(0);
});

test("header navigation tabs hover cleanly, keep the selected indicator uncovered, and never shift layout on switch", async () => {
  const expected = {
    dark: { foreground: "#f4f4f5ff", muted: "#8e939eff", hover: "#f4f4f50f" },
    light: { foreground: "#18181bff", muted: "#63636eff", hover: "#18181b0f" },
  } as const;
  for (const scheme of ["dark", "light"] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 960, height: 640, locale: "zh-CN", colorScheme: scheme,
    });
    const tabs = ["nav-overview", "nav-calls", "nav-models", "nav-settings"] as const;
    const before = tabs.map(id => app.layout(id));

    // Hovering the active tab keeps its own surface transparent so the sliding indicator stays visible.
    await app.hover("nav-overview");
    expect(app.viewStyle("nav-overview")?.backgroundColor).toBeUndefined();
    expect(app.spanStyle("id:nav-overview >> text:数据概览").color).toBe(expected[scheme].foreground);
    expect(app.spanStyle("id:nav-calls >> text:调用明细").color).toBe(expected[scheme].muted);

    // Hovering an inactive tab shows a subtle tint and brightens its label.
    await app.hover("nav-calls");
    expect(app.viewStyle("nav-calls")?.backgroundColor).toBe(expected[scheme].hover);
    expect(app.spanStyle("id:nav-calls >> text:调用明细").color).toBe(expected[scheme].foreground);
    expect(app.spanStyle("id:nav-models >> text:Cursor 模型").color).toBe(expected[scheme].muted);

    // Pressing the hovered tab clears its hover fill immediately so the indicator slides in uncovered,
    // and keeps every tab's horizontal geometry unchanged.
    await app.press("nav-calls");
    expect(app.accessibility("nav-calls")?.selected).toBe(true);
    expect(app.viewStyle("nav-calls")?.backgroundColor).toBeUndefined();
    expect(app.spanStyle("id:nav-calls >> text:调用明细").color).toBe(expected[scheme].foreground);
    expect(app.spanStyle("id:nav-overview >> text:数据概览").color).toBe(expected[scheme].muted);
    expect(tabs.map(id => app.layout(id))).toEqual(before);
  }
});

test("a single channel supports multiple API keys with independent reveal, toggle, removal, and validation", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("models-add");
  await app.type("models-url", "https://pool.invalid/v1");
  await app.type("models-api-key", "sk-pool-key-1");
  await app.press("channels-key-add");
  await app.type("models-api-key-1", "sk-pool-key-2");
  expect(app.shows("channels-keys-summary")).toBe(true);
  expect(app.accessibility("channels-keys-summary")?.name).toBe("2/2 active · round-robin");

  // Each key row toggles plaintext visibility independently.
  await app.press("models-api-key-toggle-1");
  expect(app.accessibility("models-api-key-toggle")?.name).toBe("Show API key");
  expect(app.accessibility("models-api-key-toggle-1")?.name).toBe("Hide API key");

  await app.press("channels-manual");
  await app.type("channels-manual-id", "pool-model");
  await app.press("channels-manual-add");
  await app.press("models-save");

  // Multi-key badge appears on the saved channel row.
  expect(app.accessibility("channels-keys-channel-3")?.name).toBe("2 keys");

  // Reopening edit loads both saved keys, allows adding a third, disabling one, and removing one.
  await app.press("channels-edit-channel-3");
  expect(app.value("models-api-key")).toBe("sk-pool-key-1");
  expect(app.value("models-api-key-1")).toBe("sk-pool-key-2");
  await app.press("channels-key-add");
  await app.type("models-api-key-2", "sk-pool-key-3");
  await app.press("models-api-key-enabled-1");
  expect(app.accessibility("channels-keys-summary")?.name).toBe("2/3 active · round-robin");
  await app.press("models-save");
  expect(app.accessibility("channels-keys-channel-3")?.name).toBe("2/3 keys");

  // Disabling every remaining key blocks save with a clear validation message.
  await app.press("channels-edit-channel-3");
  expect(app.value("models-api-key-2")).toBe("sk-pool-key-3");
  await app.press("models-api-key-remove-1");
  expect(app.value("models-api-key-1")).toBe("sk-pool-key-3");
  await app.press("models-api-key-enabled-0");
  await app.press("models-api-key-enabled-1");
  await app.press("models-save");
  expect(app.accessibility("models-error")?.name).toBe("Keep at least one enabled API key.");

  // Re-enabling one key succeeds and persists the remaining 2 keys (1 enabled).
  await app.press("models-api-key-enabled-1");
  await app.press("models-save");
  expect(app.accessibility("channels-keys-channel-3")?.name).toBe("1/2 keys");
});

test("multi-key channel names group discovered models, update headers live, persist scopes, and surface partial key errors", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 820,
    height: 558,
    locale: "zh-CN",
    storage: {
      "fixture.discoveryByKey": JSON.stringify({
        "sk-gpt": [{ id: "gpt-6.3-astra" }, { id: "gpt-6.2" }],
        "sk-grok-bad": { error: "HTTP 503: Service temporarily unavailable" },
        "sk-claude": [{ id: "claude-opus-5-5" }],
      }),
    },
  });
  await app.press("nav-models");
  await app.press("models-add");
  await app.type("models-url", "https://relay.invalid/v1");
  await app.type("models-api-key-label", "GPT分组");
  await app.type("models-api-key", "sk-gpt");
  await app.press("channels-key-add");
  await app.type("models-api-key-label-1", "Grok分组");
  await app.type("models-api-key-1", "sk-grok-bad");
  await app.press("channels-key-add");
  await app.type("models-api-key-label-2", "Claude分组");
  await app.type("models-api-key-2", "sk-claude");

  await app.press("channels-fetch");

  // Every enabled key renders its own named separator header, models, and inline failure.
  expect(app.shows("channels-group-header-k-1 >> text:GPT分组")).toBe(true);
  expect(app.shows("channels-group-header-k-2 >> text:Grok分组")).toBe(true);
  expect(app.shows("channels-group-header-k-3 >> text:Claude分组")).toBe(true);
  expect(app.shows("channels-group-error-k-2 >> text:HTTP 503: Service temporarily unavailable")).toBe(true);
  expect(app.shows("channels-model-gpt-6.3-astra")).toBe(true);
  expect(app.shows("channels-model-claude-opus-5-5")).toBe(true);

  // Renaming a key updates the model separator header live without invalidating fetched models.
  await app.clear("models-api-key-label");
  await app.type("models-api-key-label", "OpenAI主力");
  expect(app.shows("channels-group-header-k-1 >> text:OpenAI主力")).toBe(true);
  expect(app.shows("channels-model-gpt-6.3-astra")).toBe(true);

  // Selecting models across multiple keys and saving persists labels and per-key model lists.
  await app.press("channels-model-gpt-6.3-astra");
  await app.press("channels-model-claude-opus-5-5");
  await app.press("models-save");

  const savedKeys = JSON.parse(app.storage()["fixture.savedKeys"] ?? "[]") as Array<{
    label: string;
    enabled: boolean;
    models: string[] | null;
  }>;
  expect(savedKeys.map(({ label, enabled, models }) => ({ label, enabled, models }))).toEqual([
    { label: "OpenAI主力", enabled: true, models: ["gpt-6.3-astra", "gpt-6.2"] },
    { label: "Grok分组", enabled: true, models: null },
    { label: "Claude分组", enabled: true, models: ["claude-opus-5-5"] },
  ]);

  // Reopening edit preserves saved key names and groups saved models under their key separators immediately.
  await app.press("channels-edit-channel-3");
  expect(app.value("models-api-key-label")).toBe("OpenAI主力");
  expect(app.value("models-api-key-label-1")).toBe("Grok分组");
  expect(app.value("models-api-key-label-2")).toBe("Claude分组");
  expect(app.shows("text:OpenAI主力")).toBe(true);
  expect(app.shows("text:Claude分组")).toBe(true);
  expect(app.accessibility("channels-model-gpt-6.3-astra")?.checked).toBe("true");
  expect(app.accessibility("channels-model-claude-opus-5-5")?.checked).toBe("true");
});

test("probe failure without callId keeps error detail clickable and displays it in details dialog", async () => {
  const detail = 'HTTP 404: Model "grok-4.7" is not supported by any configured account in this group';
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 820,
    height: 558,
    locale: "zh-CN",
    clock: {},
    storage: { "fixture.probeDetailFailure": detail },
  });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "失败" });
  await app.press("models-test-status-alpha");
  expect(app.shows("model-test-dialog")).toBe(true);
  expect(app.shows("model-test-id")).toBe(false);
  expect(app.shows("model-test-detail")).toBe(true);
  expect(app.texts()).toContain(detail);
  await app.press("model-test-close");
  expect(app.shows("model-test-dialog")).toBe(false);
});

test("removing the first saved API key row keeps focus and submit working and hides keep-key guidance", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("channels-edit-south");
  expect(app.value("models-api-key")).toBe("fixture-south-key");

  // Add a second row, then remove row 0 (the saved key).
  await app.press("channels-key-add");
  await app.press("models-api-key-remove-0");

  // Only the unsaved row remains: scope note must not claim a saved key will be kept.
  expect(app.value("models-api-key")).toBe("");
  expect(app.accessibility("channels-key-note")?.name).not.toContain("Leave blank to keep");

  // Submitting from the URL input and validating missing key both focus the promoted row 0 cleanly.
  await app.submit("models-url");
  await app.press("models-save");
  expect(app.shows("models-error")).toBe(true);
  expect(app.accessibility("models-error")?.name).toBe("Enter an API key.");
  expect(app.storage()["fixture.channelWrites"]).toBeUndefined();

  // Entering a replacement key in the promoted row 0 allows saving.
  await app.type("models-api-key", "sk-after-row0-remove");
  await app.press("models-save");
  expect(app.shows("models-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south"]);
});

test("takeover self-check opens a modal dialog without shifting card layout", async () => {
  const app = await desktop();
  await app.press("cursor-toggle");
  await app.press("nav-settings");
  await app.press("settings-tab-proxy");
  expect(app.shows("cursor-takeover-check")).toBe(true);
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  const cardBefore = app.layout("cursor-proxy-card");

  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  expect(app.shows("cursor-diag-summary")).toBe(true);
  expect(app.shows("cursor-diag-roundtrip")).toBe(true);
  expect(app.shows("cursor-diag-traffic")).toBe(true);
  expect(app.texts()).toContain("OK (4 ms)");
  expect(app.texts()).toContain("No traffic yet — restart Cursor or reconfigure Remote SSH");
  expect(app.layout("cursor-proxy-card")).toMatchObject({ height: cardBefore?.height, y: cardBefore?.y });

  await app.press("cursor-takeover-close");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  expect(app.layout("cursor-proxy-card")).toMatchObject({ height: cardBefore?.height, y: cardBefore?.y });

  // Turning takeover off and running offline self-check hides the raw English proxy-not-running round-trip detail.
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  expect(app.shows("cursor-diag-roundtrip-detail")).toBe(false);
  expect(app.texts()).not.toContain("Local proxy is not running");
  await app.keyboard.press("escape");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);

  // Re-opening after Escape confirms onOpenChange synced dialog state back to Settings.
  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  await app.press("cursor-takeover-close");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
});

test("takeover self-check renders Agents window states accurately, navigates to settings, and uses toasts on error", async () => {
  const pendingDetail = "Not enabled (recommended for official models & Agents window)";
  const outdatedDetail = "Hook is outdated (update in Models settings for official models & Agents window)";

  for (const [state, label, detail, actionLabel] of [
    ["disabled", "Pending", pendingDetail, "Open settings"],
    ["notFound", "Not found", null, null],
    ["outdated", "Update needed", outdatedDetail, "Go to update"],
    ["unreadable", "Unreadable", null, null],
  ] as const) {
    const app = await desktop({ "fixture.diagnoseAgentsWindowState": state });
    await app.press("cursor-toggle");
    await app.press("nav-settings");
    await app.press("settings-tab-proxy");
    await app.press("cursor-takeover-check");
    expect(app.shows(`cursor-diag-agents-window >> text:${label}`)).toBe(true);
    if (state !== "disabled") {
      expect(app.shows("cursor-diag-agents-window >> text:Pending")).toBe(false);
    }
    expect(app.shows("cursor-diag-agents-window-detail")).toBe(detail !== null);
    expect(app.shows("cursor-diag-agents-action")).toBe(actionLabel !== null);
    if (detail && actionLabel) {
      expect(app.texts()).toContain(detail);
      expect(app.accessibility("cursor-diag-agents-action")?.name).toBe(actionLabel);
      await app.press("cursor-diag-agents-action");
      expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
      expect(app.accessibility("settings-tab-models")?.checked).toBe("true");
    } else {
      expect(app.texts()).not.toContain(pendingDetail);
      expect(app.texts()).not.toContain(outdatedDetail);
    }
  }

  // Without advanced settings support, the Agents window shortcut button is omitted.
  const noAdvanced = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US",
    host: { params: { advanced: false } },
    storage: { "fixture.diagnoseAgentsWindowState": "outdated" },
  });
  await noAdvanced.press("cursor-toggle");
  await noAdvanced.press("nav-settings");
  await noAdvanced.press("settings-tab-proxy");
  await noAdvanced.press("cursor-takeover-check");
  expect(noAdvanced.shows("cursor-diag-agents-window-detail")).toBe(true);
  expect(noAdvanced.shows("cursor-diag-agents-action")).toBe(false);

  // Initial failure shows a floating toast without opening a dialog or shifting card height, and retrying succeeds.
  const failing = await desktop({ "fixture.diagnoseTakeoverError": "diagnose failed" });
  await failing.press("cursor-toggle");
  await failing.press("nav-settings");
  await failing.press("settings-tab-proxy");
  const cardBefore = failing.layout("cursor-proxy-card");
  await failing.press("cursor-takeover-check");
  expect(failing.shows("cursor-takeover-diagnostic-error")).toBe(true);
  expect(failing.shows("cursor-takeover-diagnostic")).toBe(false);
  expect(failing.layout("cursor-proxy-card")).toMatchObject({ height: cardBefore?.height, y: cardBefore?.y });

  // Succeeding clears the error toast and opens the diagnostic dialog; failing on re-check closes the dialog and shows the toast.
  await failing.press("cursor-takeover-check");
  expect(failing.shows("cursor-takeover-diagnostic-error")).toBe(false);
  expect(failing.shows("cursor-takeover-diagnostic")).toBe(true);

  await failing.host.send("setDiagnoseTakeoverError", "diagnose failed again");
  await failing.press("cursor-takeover-recheck");
  expect(failing.shows("cursor-takeover-diagnostic-error")).toBe(true);
  expect(failing.shows("cursor-takeover-diagnostic")).toBe(false);
});

test("takeover self-check supports backdrop dismissal, in-place recheck, cancellation on close, live-state dismissal, and zh-CN unattached layout", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", clock: {},
  });
  await app.press("cursor-toggle");
  await app.press("nav-settings");
  await app.press("settings-tab-proxy");

  // Clicking the backdrop closes the dialog and allows reopening.
  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  await app.press("cursor-takeover-diagnostic-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  expect(app.texts()).toContain("OK (4 ms)");

  // Successful recheck updates the open dialog report in-place.
  await app.host.send("setDiagnoseOverride", {
    proxyRoundtripMs: 19,
    observedRequests: 5,
    lastObservedPath: "/aiserver.v1.InferenceService/StreamChat",
  });
  await app.press("cursor-takeover-recheck");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  expect(app.texts()).toContain("OK (19 ms)");
  expect(app.texts()).toContain("5 requests");
  expect(app.texts()).toContain("/aiserver.v1.InferenceService/StreamChat");

  // Closing the dialog while recheck is in-flight prevents late resolution from resurrecting it.
  await app.host.send("setDiagnoseOverride", { slowMs: 500, proxyRoundtripMs: 31 });
  await app.press("cursor-takeover-recheck");
  expect(app.enabled("cursor-takeover-recheck")).toBe(false);
  await app.press("cursor-takeover-close");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  await app.wait(600);
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  expect(app.shows("cursor-takeover-diagnostic-error")).toBe(false);

  // Closing the dialog while a failing recheck is in-flight prevents a late error toast.
  await app.host.send("setDiagnoseOverride", null);
  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  await app.host.send("setDiagnoseOverride", { slowMs: 500 });
  await app.host.send("setDiagnoseTakeoverError", "late recheck failure");
  await app.press("cursor-takeover-recheck");
  await app.press("cursor-takeover-close");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  await app.wait(600);
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);
  expect(app.shows("cursor-takeover-diagnostic-error")).toBe(false);

  // Open diagnostic dialog auto-dismisses when live takeover state turns off.
  await app.host.send("setDiagnoseOverride", null);
  await app.press("cursor-takeover-check");
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  await app.host.send("setCursorState", { enabled: false });
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);

  // Background CA state update during an offline self-check does not cancel the check,
  // while toggling takeover on does cancel the stale offline check.
  await app.host.send("setDiagnoseOverride", { slowMs: 500 });
  await app.press("cursor-takeover-check");
  expect(app.enabled("cursor-takeover-check")).toBe(false);
  await app.host.send("setCaState", { state: "untrusted" });
  await app.wait(600);
  expect(app.shows("cursor-takeover-diagnostic")).toBe(true);
  await app.press("cursor-takeover-close");

  await app.host.send("setCaState", { state: "ready" });
  await app.host.send("setDiagnoseOverride", { slowMs: 500 });
  await app.press("cursor-takeover-check");
  expect(app.enabled("cursor-takeover-check")).toBe(false);
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
  await app.wait(600);
  expect(app.shows("cursor-takeover-diagnostic")).toBe(false);

  // proxyRunning && !backendAttached hides raw English detail in zh-CN and dialog renders unclipped at 820x558.
  const zh = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "zh-CN", clock: {},
    storage: { "fixture.diagnoseBackendAttached": "no", "fixture.diagnoseAgentsWindowState": "outdated" },
  });
  await zh.press("cursor-toggle");
  await zh.press("nav-settings");
  await zh.press("settings-tab-proxy");
  await zh.press("cursor-takeover-check");
  expect(zh.shows("cursor-takeover-diagnostic")).toBe(true);
  expect(zh.shows("cursor-diag-backend >> text:异常")).toBe(true);
  expect(zh.shows("cursor-diag-roundtrip >> text:异常")).toBe(true);
  expect(zh.shows("cursor-diag-roundtrip-detail")).toBe(false);
  expect(zh.texts().join(" ")).not.toContain("Local backend is not attached");
  expect(zh.texts()).toContain("Hook 版本已过旧（请在模型设置中更新以支持官方模型和 Agents 窗口）");
  expect(zh.accessibility("cursor-diag-agents-action")?.name).toBe("前往更新");
  expect(zh.layout("cursor-takeover-diagnostic-backdrop")).toMatchObject({ width: 820, height: 558 });
  for (const id of [
    "cursor-takeover-diagnostic", "cursor-diag-title", "cursor-diag-summary", "cursor-diag-summary-hint",
    "cursor-diag-ca", "cursor-diag-settings", "cursor-diag-proxy", "cursor-diag-roundtrip",
    "cursor-diag-backend", "cursor-diag-checked-at", "cursor-takeover-recheck", "cursor-takeover-close",
  ]) {
    expect(zh.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }
  await zh.scroll("cursor-diag-scroll", 240);
  for (const id of ["cursor-diag-traffic", "cursor-diag-agents-window", "cursor-diag-agents-window-detail", "cursor-diag-agents-action"]) {
    expect(zh.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }

  // Long monospace round-trip error wraps cleanly without clipping at 820x558.
  await zh.host.send("setDiagnoseOverride", {
    backendAttached: true,
    proxyRoundtripOk: false,
    proxyRoundtripMs: null,
    proxyRoundtripError: "TLS handshake failed: x509 certificate signed by unknown authority on local proxy endpoint",
  });
  await zh.press("cursor-takeover-recheck");
  expect(zh.layout("cursor-diag-roundtrip-detail")).toMatchObject({ hidden: false, clipped: false });
});
