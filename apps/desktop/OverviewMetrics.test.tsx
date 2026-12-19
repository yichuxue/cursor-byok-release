import { expect, open, test, type App } from "nsh/test";

const totals = Array.from({ length: 20 }, (_, index) => `total-${index + 1}`);
const samples = [
  { metric: "tokens", known: ["known", "zero", "unpriced", ...totals], missing: ["missing"] },
  { metric: "cache_hit", known: ["known", "zero", "unpriced"], missing: ["missing", ...totals] },
  { metric: "cost", known: ["known", "zero"], missing: ["missing", "unpriced", ...totals] },
];

function desktop(locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, storage: { "fixture.metricSamples": "yes" }, network: {},
    clock: { time: new Date(2026, 11, 17, 10, 45, 32, 123).getTime() },
  });
}

function query(app: App) {
  return JSON.parse(app.storage()["fixture.callQuery"]);
}

function overviewScope(app: App) {
  const { startMs, endMs, modelIds } = JSON.parse(app.storage()["fixture.overview"]);
  return { startMs, endMs, modelIds };
}

function checkCleared(app: App) {
  expect(query(app).metric ?? null).toBe(null);
  for (const id of ["calls-metric", "calls-metric-toggle", "calls-metric-clear"]) expect(app.shows(id)).toBe(false);
}

async function checkExport(app: App, ids: string[]) {
  expect(query(app)).toMatchObject({ page: 1, pageSize: 20 });
  expect(app.shows(`call-status-${ids[0]}`)).toBe(true);
  if (ids.length > 20) {
    const firstPage = query(app);
    await app.press("calls-pagination >> text:2");
    expect(query(app)).toEqual({ ...firstPage, page: 2 });
    for (const id of ids.slice(20)) expect(app.shows(`call-status-${id}`)).toBe(true);
  }
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(ids);
  await app.press("calls-export-dismiss");
}

test("editing only the model preserves the exact displayed preset through drill-down and export", async () => {
  for (const preset of ["month", "week", "today", "tenMinutes", "hour"]) {
    const app = await desktop();
    if (preset !== "month") await app.press(`range-${preset}`);
    const displayed = overviewScope(app);
    await app.wait(5000);
    await app.press("range-custom");
    await app.press("range-model-beta");
    await app.press("range-apply");
    const expected = { ...displayed, modelIds: ["beta"] };
    expect(overviewScope(app)).toEqual(expected);
    await app.press("overview-metric-tokens");
    expect(query(app).scope).toEqual(expected);
    await app.press("calls-metric-toggle");
    expect(query(app)).toMatchObject({ scope: expected, metric: "tokens_missing" });
    await checkExport(app, ["missing"]);
  }
});

test("a custom draft keeps its opening scope during refresh and cancel reopens the latest preset", async () => {
  const app = await desktop();
  await app.press("range-week");
  const initial = overviewScope(app);
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.host.send("notifyChange");
  await app.wait(500);
  const refreshed = overviewScope(app);
  expect(refreshed.endMs).toBeGreaterThan(initial.endMs);
  await app.press("range-cancel");
  expect(overviewScope(app)).toEqual(refreshed);
  await app.press("range-custom");
  await app.press("range-model-beta");
  await app.host.send("notifyChange");
  await app.wait(500);
  expect(overviewScope(app).endMs).toBeGreaterThan(refreshed.endMs);
  await app.press("range-apply");
  expect(overviewScope(app)).toEqual({ ...refreshed, modelIds: ["beta"] });
});

test("all metric cards distinguish zero from missing at minimum size and keep the exact overview range in three languages", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const app = await desktop(locale);
    await app.press("range-custom");
    await app.press("range-model-beta");
    await app.press("range-fourHours");
    const scope = overviewScope(app);
    expect(scope.modelIds).toEqual(["beta"]);
    expect(scope.endMs - scope.startMs).toBe(14_400_000);
    expect(scope.endMs % 60_000).toBe(32_123);
    await app.wait(5000);
    for (const { metric } of samples) {
      const card = `overview-metric-${metric}`;
      expect(app.layout(card)).toMatchObject({ hidden: false, clipped: false });
      expect(app.accessibility(card)).toMatchObject({ role: "button", disabled: false });
      await app.press(card);
      expect(app.accessibility("nav-calls")?.selected).toBe(true);
      for (const [step, value] of [metric, `${metric}_missing`, metric].entries()) {
        if (step > 0) await app.press("calls-metric-toggle");
        expect(query(app)).toMatchObject({ metric: value, page: 1, status: "all", source: null, search: "", routes: [] });
        expect(query(app).scope).toEqual(scope);
        for (const id of ["calls-metric", "calls-metric-toggle", "calls-metric-clear", "calls-scope", "calls-clear-scope", "calls-export"]) {
          expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
        }
        expect(app.texts().join(" ")).not.toContain("%{");
        expect(app.shows("call-status-zero")).toBe(value === metric);
        expect(app.shows("call-status-missing")).toBe(value !== metric);
        expect(app.shows("call-status-known")).toBe(false);
      }
      await app.press("calls-metric-clear");
      checkCleared(app);
      expect(query(app).scope).toEqual(scope);
      expect(app.shows("call-status-zero")).toBe(true);
      expect(app.shows("call-status-missing")).toBe(true);
      await app.press("nav-overview");
      expect(overviewScope(app)).toEqual(scope);
    }
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("each metric exports its entire known and missing groups even from the second page", async () => {
  for (const { metric, known, missing } of samples) {
    const app = await desktop();
    const scope = overviewScope(app);
    await app.press(`overview-metric-${metric}`);
    expect(query(app)).toMatchObject({ metric, scope });
    await checkExport(app, known);
    await app.press("calls-metric-toggle");
    expect(query(app)).toMatchObject({ metric: `${metric}_missing`, scope });
    await checkExport(app, missing);
    await app.press("calls-metric-toggle");
    expect(query(app)).toMatchObject({ metric, scope, page: 1 });
  }
});

test("opening a metric resets prior filters and page while clearing only the metric preserves subsequent filters", async () => {
  const app = await desktop();
  await app.press("nav-calls");
  await app.press("calls-source");
  await app.press("Cursor inference");
  await app.press("calls-filter-completed");
  await app.type("calls-search", "Cursor inference");
  await app.wait(200);
  await app.press("calls-pagination >> text:2");
  expect(query(app)).toMatchObject({ page: 2, status: "completed", source: "cursor_inference", search: "cursor inference" });
  await app.press("nav-overview");
  const scope = overviewScope(app);
  await app.press("overview-metric-cost");
  expect(query(app)).toMatchObject({ metric: "cost", scope, page: 1, source: null, search: "", status: "all", routes: [] });
  expect(app.value("calls-search")).toBe("");
  await app.press("calls-source");
  await app.press("API");
  await app.press("calls-filter-error");
  await app.type("calls-search", "missing");
  await app.wait(200);
  const filters = { page: 1, scope, source: "external_api", status: "error", search: "missing" };
  expect(query(app)).toMatchObject({ ...filters, metric: "cost" });
  expect(app.shows("calls-reset")).toBe(true);
  await app.press("calls-metric-toggle");
  expect(query(app)).toMatchObject({ ...filters, metric: "cost_missing" });
  await checkExport(app, ["missing"]);
  await app.press("calls-metric-clear");
  checkCleared(app);
  expect(query(app)).toMatchObject(filters);
  expect(app.shows("call-status-missing")).toBe(true);
});

test("ordinary overview and model history links discard an earlier metric filter", async () => {
  const app = await desktop();
  for (const [link, status] of [["overview-view-calls", "all"], ["overview-calls-completed", "completed"]]) {
    await app.press("overview-metric-cache_hit");
    await app.press("calls-metric-toggle");
    expect(query(app).metric).toBe("cache_hit_missing");
    await app.press("nav-overview");
    const scope = overviewScope(app);
    await app.press(link);
    checkCleared(app);
    expect(query(app)).toMatchObject({ scope, status });
    expect(app.shows("call-status-known")).toBe(true);
    await app.press("nav-overview");
  }
  await app.press("overview-metric-cost");
  await app.press("nav-models");
  await app.press("models-history-alpha");
  checkCleared(app);
  expect(query(app).scope).toEqual({ modelIds: ["alpha"] });
  expect(app.shows("call-status-unpriced")).toBe(true);
});
