import { expect, open, test, type App } from "nsh/test";

const now = new Date(2026, 11, 17, 10, 45, 32, 123).getTime();

function desktop(storage: Record<string, string> = {}, locale = "en-US", time = now) {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: { time }, storage });
}

function query(app: App) {
  return JSON.parse(app.storage()["fixture.callQuery"]);
}

async function enter(app: App, field: string, value: string) {
  await app.clear(field);
  await app.type(field, value);
}

test("the date and model filter explains all history at minimum size and only applies explicit choices", async () => {
  for (const [locale, label, hint, history] of [
    ["zh-CN", "时间和模型", "不含结束时刻", "全部历史"],
    ["en-US", "Dates & models", "end time is excluded", "All history"],
    ["pt-BR", "Datas e modelos", "horário de término não é incluído", "Todo o histórico"],
  ]) {
    const app = await desktop({}, locale);
    await app.press("nav-calls");
    const reads = app.storage()["fixture.callReads"];
    expect(app.layout("page-title")?.width).toBeGreaterThanOrEqual(200);
    expect(app.layout("calls-search")?.width).toBeGreaterThanOrEqual(348);
    for (const selector of ["calls-source", "calls-filter-interrupted", "calls-edit-scope", "calls-export", "calls-list"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    const trigger = app.layout("calls-edit-scope")!;
    expect(trigger.y).toBe(app.layout("calls-export")!.y);
    expect(app.layout("calls-filter-interrupted")!.y).toBeGreaterThanOrEqual(trigger.y);
    expect(app.accessibility("calls-edit-scope")?.name).toBe(label);
    await app.press("calls-edit-scope");
    expect(app.accessibility("calls-scope-dialog")?.name).toBe(label);
    expect(app.texts().join(" ")).toContain(hint);
    expect(app.texts().join(" ").toLowerCase()).toContain(history.toLowerCase());
    for (const selector of ["range-start", "range-end", "range-model-beta", "range-day", "range-cancel", "range-apply"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.enabled("range-apply")).toBe(false);
    await app.press("range-model-beta");
    expect(app.value("range-start")).toBe("");
    expect(app.value("range-end")).toBe("");
    expect(app.enabled("range-apply")).toBe(true);
    await app.press("range-day");
    expect(app.enabled("range-apply")).toBe(true);
    await app.keyboard.press("escape");
    expect(app.shows("calls-scope-dialog")).toBe(false);
    await app.press("calls-edit-scope");
    expect(app.accessibility("range-model-beta")?.checked).toBe("false");
    expect(app.value("range-start")).toBe("");
    await app.press("range-cancel");
    expect(app.storage()["fixture.callReads"]).toBe(reads);
    expect(app.shows("calls-scope")).toBe(false);
    await app.press("calls-edit-scope");
    await app.press("range-model-alpha");
    await app.press("range-apply");
    expect(query(app).scope).toEqual({ modelIds: ["alpha"] });
    expect(app.accessibility("calls-scope")?.name).toBe(`${history} · Alpha · alpha-1`);
    for (const selector of ["calls-scope", "calls-clear-scope", "calls-range"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
  }
});

test("model-only history includes calls older than a year across pages and exports every matching page", async () => {
  const app = await desktop({ "fixture.history": "25", "fixture.alphaHistory": "yes" });
  await app.press("nav-calls");
  await app.press("Next page");
  await app.press("calls-edit-scope");
  await app.press("range-model-alpha");
  await app.press("range-apply");
  const scope = { modelIds: ["alpha"] };
  expect(query(app).scope).toEqual(scope);
  expect(query(app).page).toBe(1);
  expect(app.texts()).toContain("1–20 of 23");
  await app.press("Next page");
  expect(query(app).scope).toEqual(scope);
  expect(query(app).page).toBe(2);
  expect(app.texts()).toContain("21–23 of 23");
  expect(app.shows("id:call-status-call-23")).toBe(true);
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
  const archived = Array.from({ length: 22 }, (_item, index) => `call-${index + 4}`);
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["one", ...archived]);
  await app.press("calls-export-dismiss");
  await app.press("calls-edit-scope");
  expect(app.value("range-start")).toBe("");
  expect(app.value("range-end")).toBe("");
  expect(app.accessibility("range-model-alpha")?.checked).toBe("true");
  await app.press("range-model-alpha");
  expect(app.enabled("range-apply")).toBe(false);
  await app.press("range-cancel");
  expect(query(app)).toMatchObject({ scope, page: 2 });
  await app.press("calls-clear-scope");
  expect(query(app)).toMatchObject({ scope: null, page: 1 });
  expect(app.shows("calls-scope")).toBe(false);
  expect(app.texts()).toContain("1–20 of 25");
});

test("only clearing both dates switches a bounded model filter to all history", async () => {
  const app = await desktop({ "fixture.history": "4", "fixture.alphaHistory": "yes" });
  await app.press("nav-calls");
  await app.press("calls-edit-scope");
  await app.press("range-model-alpha");
  await app.press("range-day");
  await app.press("range-apply");
  expect(app.texts()).toContain("1–1 of 1");
  const reads = app.storage()["fixture.callReads"];
  await app.press("calls-edit-scope");
  await app.clear("range-start");
  expect(app.enabled("range-apply")).toBe(false);
  await enter(app, "range-start", "2025-12-16 10:45");
  expect(app.enabled("range-apply")).toBe(false);
  await enter(app, "range-start", "2026-02-30 09:00");
  expect(app.enabled("range-apply")).toBe(false);
  await enter(app, "range-start", "2026-12-17 10:00");
  expect(app.enabled("range-apply")).toBe(true);
  await app.clear("range-end");
  expect(app.enabled("range-apply")).toBe(false);
  await app.clear("range-start");
  expect(app.enabled("range-apply")).toBe(true);
  expect(app.storage()["fixture.callReads"]).toBe(reads);
  await app.press("range-apply");
  expect(query(app).scope).toEqual({ modelIds: ["alpha"] });
  expect(app.texts()).toContain("1–2 of 2");
});

test("overview custom ranges still require both dates even when a model is selected", async () => {
  const app = await desktop();
  const original = app.storage()["fixture.overview"];
  await app.press("range-custom");
  await app.press("range-model-alpha");
  expect(app.enabled("range-apply")).toBe(true);
  await app.clear("range-start");
  expect(app.enabled("range-apply")).toBe(false);
  await app.clear("range-end");
  expect(app.enabled("range-apply")).toBe(false);
  await app.press("range-cancel");
  expect(app.storage()["fixture.overview"]).toBe(original);
});

test("applying a scope resets the page but intersects existing source, status and search for reads and export", async () => {
  const app = await desktop({ "fixture.history": "103" });
  await app.press("nav-calls");
  await app.press("calls-source");
  await app.press("Cursor inference");
  await app.press("calls-filter-completed");
  await app.type("calls-search", "Cursor inference");
  await app.wait(200);
  await app.press("Next page");
  const filters = { source: "cursor_inference", status: "completed", search: "cursor inference", routes: ["cursor_agents_window", "cursor_inference"] };
  await app.press("calls-edit-scope");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  expect(query(app)).toMatchObject({ ...filters, page: 2 });
  await app.press("range-apply");
  const scope = query(app).scope;
  expect(scope.endMs - scope.startMs).toBe(14_400_000);
  expect(scope.modelIds).toEqual(["alpha"]);
  expect(query(app)).toMatchObject({ ...filters, page: 1 });
  expect(app.texts()).toContain("1–1 of 1");
  expect(app.accessibility("calls-scope")?.name).toContain("Alpha");
  expect(app.accessibility("calls-scope")?.name).not.toContain("Overview");
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["one"]);
  await app.press("calls-export-dismiss");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-calls");
  expect(query(app)).toMatchObject({ ...filters, scope });
  await app.press("calls-clear-scope");
  expect(query(app)).toMatchObject({ ...filters, scope: null, page: 1 });
  expect(app.texts()).toContain("1–20 of 35");
});

test("manual dates validate the 365-day limit and include only the start boundary even without a model catalog", async () => {
  const app = await desktop({ "fixture.empty": "yes" }, "en-US", new Date(2026, 11, 17, 10, 45).getTime());
  await app.press("nav-calls");
  await app.press("calls-edit-scope");
  expect(app.shows("range-models")).toBe(false);
  await enter(app, "range-end", "2026-12-17 10:44");
  for (const invalid of ["2026-02-30 09:00", "2026-12-17 10:44", "2026-12-17 11:00", "2025-12-17 10:43"]) {
    await enter(app, "range-start", invalid);
    expect(app.enabled("range-apply")).toBe(false);
  }
  await enter(app, "range-start", "2025-12-17 10:44");
  expect(app.enabled("range-apply")).toBe(true);
  await enter(app, "range-start", "2026-12-17 10:43");
  await app.press("range-apply");
  expect(query(app).scope.modelIds).toEqual([]);
  expect(app.shows("call-status-one")).toBe(false);
  expect(app.shows("call-status-two")).toBe(true);
  await app.press("calls-edit-scope");
  await enter(app, "range-end", "2026-12-17 10:45");
  await enter(app, "range-start", "2026-12-17 10:44");
  await app.press("range-apply");
  expect(app.shows("call-status-one")).toBe(true);
  expect(app.shows("call-status-two")).toBe(false);
});

test("editing only model IDs keeps the exact overview milliseconds and leaves the overview unchanged", async () => {
  const app = await desktop();
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  await app.press("overview-calls-completed");
  const original = query(app).scope;
  expect(original.endMs % 60_000).toBe(32_123);
  await app.wait(5000);
  await app.press("calls-edit-scope");
  expect(app.accessibility("range-model-alpha")?.checked).toBe("true");
  await app.press("range-model-beta");
  await app.press("range-apply");
  expect(query(app)).toMatchObject({ status: "completed", scope: { ...original, modelIds: ["alpha", "beta"] } });
  await app.press("nav-overview");
  expect(JSON.parse(app.storage()["fixture.overview"])).toMatchObject(original);
});

test("same-name models have distinct labels and a catalog reorder never changes the draft ID", async () => {
  const app = await desktop({ "fixture.orderCatalog": "same", "fixture.orderChanged": "yes" });
  await app.press("nav-calls");
  await app.press("calls-edit-scope");
  await app.press("range-day");
  const start = app.value("range-start");
  await app.scroll("range-models", 52);
  for (const id of ["shared-0", "shared-1"]) {
    expect(app.accessibility(`range-model-${id}`)?.name).toContain(id);
    expect(app.layout(`range-model-${id}`)).toMatchObject({ hidden: false, clipped: false });
  }
  await app.press("range-model-shared-1");
  await app.wait(600);
  expect(app.value("range-start")).toBe(start);
  await app.press("range-apply");
  expect(query(app).scope.modelIds).toEqual(["shared-1"]);
  expect(app.accessibility("calls-scope")?.name).toContain("shared-1");
  expect(app.texts()).toContain("No matching requests");
});

test("disabled IDs remain explicit until removed, and a matching historical name never substitutes for an ID", async () => {
  const app = await desktop({ "fixture.testChanged": "removed" });
  await app.press("nav-calls");
  await app.press("calls-edit-scope");
  await app.press("range-model-alpha");
  await app.press("range-day");
  await app.press("range-apply");
  const applied = query(app).scope;
  await app.press("calls-edit-scope");
  await app.press("range-model-beta");
  await app.wait(600);
  expect(query(app).scope).toEqual(applied);
  expect(app.accessibility("range-model-alpha")).toMatchObject({ checked: "true", name: "Unavailable model · alpha" });
  expect(app.accessibility("range-model-beta")?.checked).toBe("true");
  expect(app.enabled("range-apply")).toBe(false);
  await app.press("range-model-alpha");
  expect(app.shows("range-model-alpha")).toBe(false);
  await app.press("range-apply");
  expect(query(app).scope).toEqual({ ...applied, modelIds: ["beta"] });
  expect(app.texts()).toContain("No matching requests");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
});
