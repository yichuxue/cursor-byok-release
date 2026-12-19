import { expect, open, test, type App } from "nsh/test";

const pages = ["models", "settings"] as const;

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, storage, network: {},
    clock: { time: new Date(2026, 11, 17, 10, 45).getTime() },
  });
}

function query(app: App) {
  return JSON.parse(app.storage()["fixture.callQuery"]);
}

function checkHistory(app: App, modelId: string) {
  expect(app.accessibility("nav-calls")?.selected).toBe(true);
  expect(app.value("calls-search")).toBe("");
  expect(query(app)).toMatchObject({ page: 1, status: "all", source: "model_test", search: "", routes: [] });
  expect(query(app).scope).toEqual({ modelIds: [modelId] });
  expect(app.shows("call-status-one")).toBe(false);
  expect(app.shows("call-status-two")).toBe(false);
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
}

async function openTestCall(app: App, pageSize: number) {
  const reads = Number(app.storage()["fixture.callReads"] ?? 0);
  expect(app.accessibility("model-test-id")?.name).toBe("test-1");
  await app.press("request-call-history");
  await app.wait(200);
  expect(app.shows("model-test-dialog")).toBe(false);
  expect(app.accessibility("nav-calls")?.selected).toBe(true);
  expect(app.value("calls-search")).toBe("test-1");
  expect(query(app)).toMatchObject({
    page: 1, pageSize, status: "all", source: "model_test", searchMode: "call_id", search: "test-1", scope: null, routes: [],
  });
  expect(query(app).metric ?? null).toBe(null);
  expect(app.shows("calls-metric")).toBe(false);
  expect(app.shows("calls-scope")).toBe(false);
  expect(app.shows('id:call-row-["model_test","test-1"]')).toBe(true);
  expect(Number(app.storage()["fixture.callReads"])).toBe(reads + 1);
  expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["test-1"]);
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  expect(app.storage()["fixture.exportQuery"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
}

test("test receipts locate one call by source and exact ID on both pages in all three languages", async () => {
  for (const [locale, name, mode, source] of [
    ["zh-CN", "查看本次调用", "精确匹配调用 ID", "模型测试"],
    ["en-US", "View call", "Exact call ID", "Model test"],
    ["pt-BR", "Ver chamada", "ID exato da chamada", "Teste de modelo"],
  ]) {
    for (const page of pages) {
      const app = await desktop({
        "fixture.failed": page === "settings" ? "yes" : "",
        "fixture.calls": JSON.stringify([
          { id: "test-10", conversationId: "", route: "model_test" },
          { id: "test-1", conversationId: "other", route: "cursor_official" },
        ]),
      }, locale);
      await app.press(`nav-${page}`);
      await app.press(page === "models" ? "models-test-alpha" : "settings-test");
      await app.press(`${page}-send`);
      await app.press(`${page}-test-details-alpha`);
      expect(app.storage()["fixture.callQuery"]).toBeUndefined();
      expect(app.layout("request-call-history")).toMatchObject({ hidden: false, clipped: false });
      expect(app.accessibility("request-call-history")).toMatchObject({ role: "button", name, disabled: false });
      await openTestCall(app, 20);
      expect(app.accessibility("calls-search-mode")?.value).toBe(mode);
      expect(app.accessibility("calls-source")?.value).toBe(source);
      expect(app.shows("call-status-test-10")).toBe(false);
      expect(app.shows('id:call-row-["cursor_official","test-1"]')).toBe(false);
      await app.press(`nav-${page}`);
      expect(app.enabled(`${page}-test-details-alpha`)).toBe(true);
      await app.press(`${page}-test-history-alpha`);
      expect(query(app)).toMatchObject({ search: "", source: "model_test", scope: { modelIds: ["alpha"] } });
      expect(query(app).searchMode).toBeUndefined();
      expect(app.shows("call-status-test-10")).toBe(true);
      expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
    }
  }
});

test("a stopped test replaces the filtered second page with its exact call and keeps the page size", async () => {
  const app = await desktop({
    "fixture.slow": "yes",
    "fixture.calls": JSON.stringify(Array.from({ length: 55 }, (_, index) => ({
      id: `prior-${index}`, conversationId: "Old-Session", route: "cursor_inference",
    }))),
  });
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  await app.press("overview-metric-cost");
  await app.press("calls-source");
  await app.press("Cursor inference");
  await app.press("calls-filter-completed");
  await app.press("calls-search-mode");
  await app.press("Exact session ID");
  await app.type("calls-search", "Old-Session");
  await app.wait(200);
  await app.press("calls-page-size");
  await app.press("50 per page");
  await app.press("Next page");
  expect(query(app)).toMatchObject({
    page: 2, pageSize: 50, source: "cursor_inference", status: "completed", metric: "cost",
    scope: { modelIds: ["alpha"] }, searchMode: "session_id", search: "Old-Session",
  });
  expect(query(app).scope.endMs).toBeGreaterThan(query(app).scope.startMs);
  await app.press("nav-settings");
  await app.press("settings-test");
  await app.press("settings-send");
  await app.press("settings-stop");
  await app.press("settings-test-details-alpha");
  await openTestCall(app, 50);
  expect(app.accessibility("call-status-test-1")?.name).toContain("Canceled");
});

test("successful tests on both pages open the model's test history at minimum size in all three languages", async () => {
  for (const [locale, source, completed] of [
    ["zh-CN", "模型测试", "已完成"], ["en-US", "Model test", "Completed"], ["pt-BR", "Teste de modelo", "Concluída"],
  ]) {
    for (const page of pages) {
      const app = await desktop({}, locale);
      const trigger = `${page}-test-history-alpha`;
      await app.press(`nav-${page}`);
      expect(app.shows(trigger)).toBe(false);
      await app.press(page === "models" ? "models-test-alpha" : "settings-test");
      expect(app.shows(trigger)).toBe(false);
      expect(app.storage()["fixture.tests"]).toBeUndefined();
      await app.press(`${page}-send`);
      expect(app.storage()["fixture.callQuery"]).toBeUndefined();
      expect(app.layout(trigger)).toMatchObject({ hidden: false, clipped: false });
      expect(app.accessibility(trigger)).toMatchObject({ role: "button", disabled: false });
      expect(app.accessibility(trigger)?.name).not.toContain("%{");
      expect(app.layout(page === "models" ? "models-dismiss" : "settings-test")).toMatchObject({ hidden: false, clipped: false });
      await app.press(trigger);
      checkHistory(app, "alpha");
      expect(app.accessibility("calls-source")?.value).toBe(source);
      expect(app.accessibility("call-status-test-1")?.name).toContain(completed);
      expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
    }
  }
});

test("test history replaces a dated, searched second page and preserves the model search and collapsed channels", async () => {
  const app = await desktop({ "fixture.history": "103" });
  await app.press("nav-calls");
  await app.press("calls-source");
  await app.press("Cursor inference");
  await app.press("calls-filter-completed");
  await app.type("calls-search", "Cursor inference");
  await app.wait(200);
  await app.press("calls-edit-scope");
  await app.press("range-day");
  await app.press("range-apply");
  await app.press("Next page");
  expect(query(app)).toMatchObject({ page: 2, source: "cursor_inference", status: "completed", search: "cursor inference" });
  expect(query(app).scope.endMs).toBeGreaterThan(query(app).scope.startMs);
  await app.press("nav-models");
  await app.press("channels-toggle-south");
  await app.type("models-search", " BeTa-2 ");
  await app.press("models-test-beta");
  await app.press("models-send");
  await app.press("models-test-history-beta");
  checkHistory(app, "beta");
  expect(app.accessibility("call-status-test-1")?.name).toContain("beta-2");
  await app.press("nav-models");
  expect(app.value("models-search")).toBe(" BeTa-2 ");
  expect(app.shows("models-row-beta")).toBe(true);
  await app.press("models-clear");
  expect(app.accessibility("channels-toggle-south")?.expanded).toBe(false);
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["beta"]);
});

test("failed and stopped tests lead to their recorded status without retrying the test", async () => {
  for (const page of pages) {
    for (const [flag, status] of [["failed", "Failed"], ["slow", "Canceled"]]) {
      const app = await desktop({ [`fixture.${flag}`]: "yes" });
      const trigger = `${page}-test-history-alpha`;
      await app.press(`nav-${page}`);
      await app.press(page === "models" ? "models-test-alpha" : "settings-test");
      await app.press(`${page}-send`);
      if (flag === "slow") {
        expect(app.shows(trigger)).toBe(false);
        expect(app.storage()["fixture.callQuery"]).toBeUndefined();
        await app.press(`${page}-stop`);
      }
      await app.press(trigger);
      checkHistory(app, "alpha");
      expect(app.accessibility("call-status-test-1")?.name).toContain(status);
      expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
    }
  }
});

test("another confirmation hides the previous link and a new version invalidates it on both pages", async () => {
  for (const page of pages) {
    const app = await desktop();
    const trigger = `${page}-test-history-alpha`;
    const preview = page === "models" ? "models-test-alpha" : "settings-test";
    await app.press(`nav-${page}`);
    await app.press(preview);
    await app.press(`${page}-send`);
    expect(app.enabled(trigger)).toBe(true);
    await app.press(preview);
    expect(app.shows(trigger)).toBe(false);
    await app.press(page === "models" ? "models-cancel-test" : "settings-cancel");
    expect(app.enabled(trigger)).toBe(true);
    await app.host.send("changeChannel", { id: "north" });
    expect(app.shows(trigger)).toBe(false);
    await app.press(page === "models" ? "nav-settings" : "nav-models");
    expect(app.shows("models-test-history-alpha")).toBe(false);
    expect(app.shows("settings-test-history-alpha")).toBe(false);
    expect(app.storage()["fixture.callQuery"]).toBeUndefined();
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }
});

test("a failure before any test record exists shows an empty scope even with a previous model test", async () => {
  const app = await desktop();
  await app.press("nav-settings");
  await app.press("settings-test");
  await app.press("settings-send");
  await app.press("nav-models");
  await app.press("models-test-beta");
  await app.host.send("testInProgress", true);
  expect(app.enabled("models-send")).toBe(true);
  await app.press("models-send");
  expect(app.texts()).toContain("Test failed");
  expect(app.shows("models-test-details-beta")).toBe(false);
  await app.press("models-test-history-beta");
  checkHistory(app, "beta");
  expect(app.texts()).toContain("No matching requests");
  expect(app.shows("calls-reset")).toBe(true);
  expect(app.shows("call-status-test-1")).toBe(false);
  expect(app.shows("calls-list")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});
