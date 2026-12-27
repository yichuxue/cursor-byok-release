import { expect, open, test, type App } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, storage, clock: {} });
}

function query(app: App) {
  return JSON.parse(app.storage()["fixture.callQuery"]);
}

async function mode(app: App, title: string) {
  await app.press("calls-search-mode");
  await app.press(title);
  expect(app.accessibility("calls-search-mode")?.value).toBe(title);
}

async function search(app: App, text: string) {
  if (app.value("calls-search")) await app.clear("calls-search");
  await app.paste("calls-search", { text });
  await app.wait(200);
  expect(app.value("calls-search")).toBe(text);
}

async function checkExport(app: App, ids: string[]) {
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(ids);
  await app.press("calls-export-dismiss");
}

test("refocusing exact call search replaces the previous selection ID without clearing other filters", async () => {
  const first = "cursor-editor-selection-00000000-0000-4000-8000-000000000001";
  const second = "cursor-editor-selection-00000000-0000-4000-8000-000000000002";
  const app = await desktop({ "fixture.calls": JSON.stringify([
    { id: first, conversationId: "", route: "cursor_editor", status: "completed" },
    { id: second, conversationId: "", route: "cursor_editor", status: "completed" },
    { id: second, conversationId: "", route: "external_api", status: "completed" },
  ]) });
  await app.press("nav-calls");
  await app.press("calls-source");
  await app.press("Cursor editor route");
  await app.press("calls-filter-completed");
  await mode(app, "Exact call ID");
  await app.paste("calls-search", { text: first });
  await app.wait(200);
  expect(app.shows(`call-status-${first}`)).toBe(true);
  const previous = query(app);
  await app.press("nav-settings");
  await app.press("nav-calls");
  expect(app.value("calls-search")).toBe(first);
  expect(query(app)).toEqual(previous);
  await app.paste("calls-search", { text: second });
  expect(app.value("calls-search")).toBe(second);
  await app.wait(200);
  expect(query(app)).toMatchObject({ search: second, searchMode: "call_id", source: "cursor_editor", status: "completed", routes: [] });
  expect(app.shows(`call-status-${first}`)).toBe(false);
  expect(app.shows(`call-status-${second}`)).toBe(true);
  expect(app.texts()).toContain("1–1 of 1");
});

test("switching modes preserves the query and only refocusing an exact search selects it", async () => {
  const app = await desktop();
  await app.press("nav-calls");
  await mode(app, "Exact call ID");
  await search(app, "one");
  await app.submit("calls-search");
  await mode(app, "Exact session ID");
  expect(app.value("calls-search")).toBe("one");
  expect(query(app)).toMatchObject({ searchMode: "session_id", search: "one" });
  await app.paste("calls-search", { text: "thread-" });
  expect(app.value("calls-search")).toBe("thread-");
  await app.paste("calls-search", { text: "a" });
  await app.wait(200);
  expect(query(app)).toMatchObject({ searchMode: "session_id", search: "thread-a" });
  expect(app.shows("call-status-one")).toBe(true);
  await app.submit("calls-search");
  await mode(app, "All fields");
  expect(app.value("calls-search")).toBe("thread-a");
  await app.paste("calls-search", { text: "bc" });
  await app.wait(200);
  expect(app.value("calls-search")).toBe("thread-abc");
  expect(query(app).searchMode).toBeUndefined();
  expect(query(app).search).toBe("thread-abc");
});

test("exact modes preserve case and edge spaces, never matching model names, route aliases or partial IDs", async () => {
  const target = " AbC_% ";
  const app = await desktop({ "fixture.calls": JSON.stringify([
    { id: target, conversationId: "unrelated", route: "external_api" },
    { id: " Abc_% ", conversationId: " AbC_%  ", route: "external_api" },
    { id: "AbC_%", conversationId: " abc_% ", route: "cursor_editor" },
    { id: " AbC_% 2", conversationId: "AbC_%", route: "cursor_editor" },
    { id: "session-match", conversationId: target, route: "local_byok" },
    { id: "model-match", conversationId: "unrelated", model: target, route: "external_api" },
  ]) });
  await app.press("nav-calls");
  await search(app, target);
  expect(query(app).search).toBe("abc_%");
  expect(query(app).searchMode).toBeUndefined();
  expect(app.texts()).toContain("1–6 of 6");
  await mode(app, "Exact call ID");
  await app.wait(200);
  expect(query(app)).toMatchObject({ searchMode: "call_id", search: target, routes: [], page: 1 });
  expect(app.texts()).toContain("1–1 of 1");
  await checkExport(app, [target]);
  await mode(app, "Exact session ID");
  expect(query(app)).toMatchObject({ searchMode: "session_id", search: target, routes: [] });
  await checkExport(app, ["session-match"]);
  await search(app, "API");
  expect(query(app)).toMatchObject({ searchMode: "session_id", search: "API", routes: [] });
  expect(app.texts()).toContain("No matching requests");
  await mode(app, "All fields");
  await app.wait(200);
  expect(app.value("calls-search")).toBe("API");
  expect(query(app).searchMode).toBeUndefined();
  expect(query(app)).toMatchObject({ search: "api", routes: ["external_api"] });
  expect(app.texts()).toContain("1–3 of 3");
});

test("mixed Unicode whitespace is empty for exact IDs and only trimmed at the edges of an all-fields search", async () => {
  const whitespace = "\uFEFF\u0085\u00A0\u3000\u0085";
  const target = `${whitespace}AbC\u0085XY${whitespace}`;
  const app = await desktop({ "fixture.calls": JSON.stringify([
    { id: target, conversationId: "another-session", route: "external_api" },
    { id: "session-hit", conversationId: target, route: "local_byok" },
    { id: "AbC\u0085XY", conversationId: "AbC\u0085XY", route: "cursor_editor" },
  ]) });
  await app.press("nav-calls");
  await search(app, whitespace);
  expect(query(app)).toMatchObject({ search: "", routes: [] });
  expect(app.texts()).toContain("1–3 of 3");
  const reads = app.storage()["fixture.callReads"];
  for (const title of ["Exact call ID", "Exact session ID"]) {
    await mode(app, title);
    for (const blank of ["\u0085", "\uFEFF", whitespace]) {
      await search(app, blank);
      expect(app.shows("calls-id-required")).toBe(true);
      expect(app.enabled("calls-export")).toBe(false);
      expect(app.storage()["fixture.callReads"]).toBe(reads);
      expect(app.storage()["fixture.exportQuery"]).toBeUndefined();
    }
  }
  await search(app, target);
  expect(query(app)).toMatchObject({ searchMode: "session_id", search: target, routes: [] });
  await checkExport(app, ["session-hit"]);
  await mode(app, "Exact call ID");
  await checkExport(app, [target]);
  await mode(app, "All fields");
  await app.wait(200);
  expect(query(app)).toMatchObject({ search: "abc\u0085xy", routes: [] });
  await search(app, `${whitespace}API${whitespace}`);
  expect(query(app)).toMatchObject({ search: "api", routes: ["external_api"] });
  await checkExport(app, [target]);
});

test("an empty exact search blocks reads and exports, including refresh, navigation and changes to other filters", async () => {
  const app = await desktop();
  await app.press("nav-calls");
  const reads = app.storage()["fixture.callReads"];
  await mode(app, "Exact call ID");
  expect(app.accessibility("calls-id-required")?.name).toBe("Enter the full call ID.");
  expect(app.shows("calls-pagination")).toBe(false);
  expect(app.shows("calls-list")).toBe(false);
  expect(app.enabled("calls-export")).toBe(false);
  await search(app, "   ");
  await app.press("calls-filter-completed");
  await app.press("refresh");
  await app.press("nav-settings");
  await app.press("nav-calls");
  await mode(app, "Exact session ID");
  expect(app.accessibility("calls-id-required")?.name).toBe("Enter the full session ID.");
  expect(app.enabled("calls-export")).toBe(false);
  await expect(app.press("calls-export")).rejects.toMatchObject({ code: "ERR_NSH_TEST_DISABLED" });
  expect(app.storage()["fixture.callReads"]).toBe(reads);
  expect(app.storage()["fixture.exportQuery"]).toBeUndefined();
  expect(app.shows("calls-retry")).toBe(false);
  await search(app, "thread-a");
  expect(query(app)).toMatchObject({ searchMode: "session_id", search: "thread-a", status: "completed" });
  expect(app.enabled("calls-export")).toBe(true);
  expect(app.shows("call-status-one")).toBe(true);
  await app.clear("calls-search");
  expect(app.shows("calls-list")).toBe(false);
  expect(app.enabled("calls-export")).toBe(false);
});

test("quitting before a search settles skips the delayed request log query", async () => {
  const app = await desktop({ "fixture.slowShutdown": "yes" });
  await app.press("nav-calls");
  const reads = app.storage()["fixture.callReads"];
  await app.paste("calls-search", { text: "alpha" });
  expect(app.value("calls-search")).toBe("alpha");
  expect(query(app).search).toBe("");
  await app.quitRequest();
  await app.wait(200);
  expect(app.quit()).toBe(false);
  expect(app.storage()["fixture.callReads"]).toBe(reads);
  expect(query(app).search).toBe("");
  expect(app.shows("calls-retry")).toBe(false);
  await app.wait(900);
  expect(app.quit()).toBe(true);
  expect(app.storage()["fixture.callReads"]).toBe(reads);
});

test("a slow page completing after quit cannot refresh a changed snapshot", async () => {
  const app = await desktop({ "fixture.history": "41", "fixture.slowPage": "yes", "fixture.slowShutdown": "yes" });
  await app.press("nav-calls");
  await app.press("Next page");
  expect(query(app).page).toBe(2);
  const reads = app.storage()["fixture.callReads"];
  await app.host.send("notifyChange");
  expect(app.storage()["fixture.reads"]).toBe("2");
  await app.quitRequest();
  await app.wait(600);
  expect(app.quit()).toBe(false);
  expect(app.storage()["fixture.callReads"]).toBe(reads);
  expect(app.shows("calls-retry")).toBe(false);
  await app.wait(500);
  expect(app.quit()).toBe(true);
  expect(app.storage()["fixture.callReads"]).toBe(reads);
});

test("a late send attempt cannot populate request details while quitting", async () => {
  const app = await desktop({ "fixture.slowAttempts": "one", "fixture.slowShutdown": "yes" });
  await app.press("nav-calls");
  await app.press("call-status-one");
  await app.press("call-tab-attempts");
  expect(app.shows("call-details-dialog")).toBe(true);
  expect(app.shows("call-attempts-loading")).toBe(true);
  await app.quitRequest();
  await app.wait(800);
  expect(app.quit()).toBe(false);
  for (const id of ["call-details-dialog", "call-attempts-loading", "call-attempts-list", "call-attempts-error"]) {
    expect(app.shows(id)).toBe(false);
  }
  expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["one"]);
  await app.wait(300);
  expect(app.quit()).toBe(true);
});

test("a late page cannot repopulate an empty ID query or make old results exportable", async () => {
  const app = await desktop({ "fixture.history": "41", "fixture.slowPage": "yes" });
  await app.press("nav-calls");
  await app.press("Next page");
  expect(query(app).page).toBe(2);
  const reads = app.storage()["fixture.callReads"];
  await mode(app, "Exact call ID");
  await app.wait(700);
  expect(app.shows("calls-id-required")).toBe(true);
  expect(app.shows("calls-pagination")).toBe(false);
  expect(app.shows("calls-list")).toBe(false);
  expect(app.enabled("calls-export")).toBe(false);
  expect(app.storage()["fixture.callReads"]).toBe(reads);
  await search(app, "call-41");
  expect(query(app)).toMatchObject({ page: 1, search: "call-41", searchMode: "call_id" });
  expect(app.shows("call-status-call-41")).toBe(true);
  await checkExport(app, ["call-41"]);
});

test("call IDs can match multiple sources while session search excludes request ID placeholders and model tests", async () => {
  const app = await desktop({ "fixture.calls": JSON.stringify([
    { id: "cursor:Run42", conversationId: "Run42", route: "cursor_official" },
    { id: "cursor:Run42", conversationId: "cursor:Run42", route: "external_api" },
    { id: "Run42", conversationId: "Run42", route: "local_byok" },
    { id: "model-test-42", conversationId: "Run42", route: "model_test" },
    { id: "real-session", conversationId: "Run42", route: "cursor_inference" },
  ]) });
  await app.press("nav-calls");
  await mode(app, "Exact call ID");
  await search(app, "cursor:Run42");
  expect(app.texts()).toContain("1–2 of 2");
  await checkExport(app, ["cursor:Run42", "cursor:Run42"]);
  await app.press("calls-source");
  await app.press("Cursor");
  expect(query(app).source).toBe("cursor_official");
  expect(app.texts()).toContain("1–1 of 1");
  await app.press("calls-source");
  await app.press("All sources");
  await mode(app, "Exact session ID");
  expect(app.texts()).toContain("No matching requests");
  await search(app, "Run42");
  expect(app.texts()).toContain("1–1 of 1");
  await checkExport(app, ["real-session"]);
});

test("exact searches intersect overview metrics, dates, models, status and source until a new overview link resets them", async () => {
  const app = await desktop({ "fixture.metricSamples": "yes" });
  await app.press("range-custom");
  await app.press("range-model-beta");
  await app.press("range-fourHours");
  await app.press("overview-metric-cost");
  const scope = query(app).scope;
  expect(scope.modelIds).toEqual(["beta"]);
  await mode(app, "Exact call ID");
  await search(app, "missing");
  await app.press("calls-filter-error");
  await app.press("calls-source");
  await app.press("API");
  expect(app.shows("calls-reset")).toBe(true);
  await app.press("calls-metric-toggle");
  expect(query(app)).toMatchObject({ searchMode: "call_id", search: "missing", source: "external_api", status: "error", metric: "cost_missing", scope });
  await checkExport(app, ["missing"]);
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-calls");
  expect(app.value("calls-search")).toBe("missing");
  expect(app.accessibility("calls-search-mode")?.value).toBe("Exact call ID");
  expect(query(app)).toMatchObject({ searchMode: "call_id", search: "missing", source: "external_api", status: "error", metric: "cost_missing", scope });
  await app.press("nav-overview");
  await app.press("overview-view-calls");
  expect(query(app)).toMatchObject({ search: "", routes: [], status: "all", source: null, page: 1, scope });
  expect(query(app).searchMode).toBeUndefined();
  expect(app.accessibility("calls-search-mode")?.value).toBe("All fields");
  await mode(app, "Exact session ID");
  await search(app, "missing");
  await app.press("calls-reset");
  expect(query(app).searchMode).toBeUndefined();
  expect(app.value("calls-search")).toBe("");
  expect(app.shows("calls-scope")).toBe(false);
});

test("round-tripping cache hit rate and clearing the metric keeps all-fields search, source and period", async () => {
  const app = await desktop({ "fixture.metricSamples": "yes" });
  await app.press("range-hour");
  await app.press("overview-metric-cache_hit");
  const scope = query(app).scope;
  expect(scope.endMs - scope.startMs).toBe(3_600_000);
  expect(scope.modelIds).toEqual([]);
  await app.press("calls-source");
  await app.press("Cursor inference");
  await search(app, "alpha-1");
  const kept = { source: "cursor_inference", search: "alpha-1", routes: [], status: "all", page: 1, scope };
  expect(app.accessibility("calls-metric")?.name).toBe("Calls included in Cache hit rate");
  expect(app.accessibility("calls-metric-toggle")?.name).toBe("Show excluded");
  expect(query(app)).toMatchObject({ ...kept, metric: "cache_hit" });
  expect(query(app).searchMode).toBeUndefined();
  expect(app.texts()).toContain("1–2 of 2");
  for (const id of ["call-status-zero", "call-status-total-1"]) expect(app.shows(id)).toBe(false);
  await checkExport(app, ["known", "unpriced"]);
  await app.press("calls-metric-toggle");
  expect(app.accessibility("calls-metric")?.name).toBe("Calls excluded from Cache hit rate");
  expect(app.accessibility("calls-metric-toggle")?.name).toBe("Show included");
  expect(query(app)).toMatchObject({ ...kept, metric: "cache_hit_missing" });
  expect(app.texts()).toContain("1–20 of 20");
  expect(app.shows("call-status-total-1")).toBe(true);
  for (const id of ["call-status-known", "call-status-missing"]) expect(app.shows(id)).toBe(false);
  await app.press("calls-metric-toggle");
  expect(app.accessibility("calls-metric")?.name).toBe("Calls included in Cache hit rate");
  expect(query(app)).toMatchObject({ ...kept, metric: "cache_hit" });
  await checkExport(app, ["known", "unpriced"]);
  await app.press("calls-metric-clear");
  for (const id of ["calls-metric", "calls-metric-toggle", "calls-metric-clear"]) expect(app.shows(id)).toBe(false);
  expect(app.shows("calls-scope")).toBe(true);
  expect(app.value("calls-search")).toBe("alpha-1");
  expect(app.accessibility("calls-source")?.value).toBe("Cursor inference");
  expect(query(app)).toMatchObject({ ...kept, metric: null });
  expect(app.texts()).toContain("1–20 of 22");
  for (const id of ["call-status-known", "call-status-total-1"]) expect(app.shows(id)).toBe(true);
  for (const id of ["call-status-zero", "call-status-missing"]) expect(app.shows(id)).toBe(false);
  expect(app.requests()).toEqual([]);
});

test("round-tripping token usage and clearing from missing keeps exact session search, source and custom period", async () => {
  const app = await desktop({ "fixture.metricSamples": "yes" });
  await app.press("range-custom");
  await app.press("range-model-beta");
  await app.press("range-fourHours");
  await app.press("overview-metric-tokens");
  const scope = query(app).scope;
  expect(scope.modelIds).toEqual(["beta"]);
  expect(scope.endMs - scope.startMs).toBe(4 * 3_600_000);
  await mode(app, "Exact session ID");
  await search(app, "thread-b");
  await app.press("calls-source");
  await app.press("API");
  const kept = { searchMode: "session_id", search: "thread-b", routes: [], source: "external_api", status: "all", page: 1, scope };
  expect(app.accessibility("calls-metric")?.name).toBe("Calls included in Token usage");
  expect(app.accessibility("calls-metric-toggle")?.name).toBe("Show excluded");
  expect(query(app)).toMatchObject({ ...kept, metric: "tokens" });
  expect(app.shows("call-status-zero")).toBe(true);
  expect(app.shows("call-status-missing")).toBe(false);
  await checkExport(app, ["zero"]);
  await app.press("calls-metric-toggle");
  expect(app.accessibility("calls-metric")?.name).toBe("Calls excluded from Token usage");
  expect(app.accessibility("calls-metric-toggle")?.name).toBe("Show included");
  expect(query(app)).toMatchObject({ ...kept, metric: "tokens_missing" });
  expect(app.shows("call-status-missing")).toBe(true);
  expect(app.shows("call-status-zero")).toBe(false);
  await checkExport(app, ["missing"]);
  await app.press("calls-metric-toggle");
  expect(app.accessibility("calls-metric")?.name).toBe("Calls included in Token usage");
  expect(query(app)).toMatchObject({ ...kept, metric: "tokens" });
  await app.press("calls-metric-toggle");
  expect(query(app)).toMatchObject({ ...kept, metric: "tokens_missing" });
  await app.press("calls-metric-clear");
  for (const id of ["calls-metric", "calls-metric-toggle", "calls-metric-clear"]) expect(app.shows(id)).toBe(false);
  expect(app.accessibility("calls-scope")?.name).toContain("Beta");
  expect(app.value("calls-search")).toBe("thread-b");
  expect(app.accessibility("calls-search-mode")?.value).toBe("Exact session ID");
  expect(app.accessibility("calls-source")?.value).toBe("API");
  expect(query(app)).toMatchObject({ ...kept, metric: null });
  expect(app.texts()).toContain("1–2 of 2");
  for (const id of ["call-status-zero", "call-status-missing"]) expect(app.shows(id)).toBe(true);
  await checkExport(app, ["zero", "missing"]);
  expect(app.requests()).toEqual([]);
});

test("all three search modes and the ID hint fit the minimum window in every language", async () => {
  for (const [locale, label, all, call, session, hint] of [
    ["zh-CN", "搜索方式", "综合搜索", "精确匹配调用 ID", "精确匹配会话 ID", "请输入完整的会话 ID。"],
    ["en-US", "Search mode", "All fields", "Exact call ID", "Exact session ID", "Enter the full session ID."],
  ]) {
    const app = await desktop({}, locale);
    await app.press("nav-calls");
    expect(app.accessibility("calls-search-mode")).toMatchObject({ name: label, value: all });
    await app.press("calls-search-mode");
    for (const title of [all, call, session]) expect(app.layout(`text:${title}`)).toMatchObject({ hidden: false, clipped: false });
    await app.press(session);
    expect(app.accessibility("calls-search")?.name).toBe(session);
    expect(app.accessibility("calls-id-required")?.name).toBe(hint);
    for (const selector of ["page-title", "calls-search-mode", "calls-search", "calls-source", "calls-id-required", "calls-export"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.layout("page-title")!.width).toBeGreaterThanOrEqual(200);
    const field = app.layout("calls-search")!;
    const trigger = app.layout("calls-search-mode")!;
    expect(trigger.x).toBeGreaterThan(field.x + 200);
    expect(trigger.x + trigger.width).toBeLessThanOrEqual(field.x + field.width);
    expect(app.texts().join(" ")).not.toContain("log.");
    expect(app.requests()).toEqual([]);
  }
});
