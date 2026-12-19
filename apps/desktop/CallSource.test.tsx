import { expect, open, test, type App } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: {}, storage });
}

async function selectSource(app: App, title: string) {
  await app.press("calls-source");
  await app.press(title);
}

function query(app: App) {
  return JSON.parse(app.storage()["fixture.callQuery"]);
}

test("Git commit source, localized search and export exclude legacy BYOK and official calls", async () => {
  for (const [locale, label, setting] of [
    ["zh-CN", "Git 提交", "Git 提交设置"],
    ["en-US", "Git commit", "Git commit settings"],
    ["pt-BR", "Commit do Git", "Configurações de commit do Git"],
  ]) {
    const app = await desktop({ "fixture.gitCommits": "yes", "fixture.official": "yes" }, locale);
    await app.press("nav-calls");
    expect(app.texts().filter(text => text.endsWith(` · ${label}`))).toHaveLength(1);
    await selectSource(app, label);
    expect(query(app)).toMatchObject({ source: "git_commit", search: "", routes: [] });
    expect(app.accessibility("calls-source")?.value).toBe(label);
    expect(app.layout("calls-source")).toMatchObject({ hidden: false, clipped: false });
    expect(app.shows("id:call-status-commit-message-legacy")).toBe(false);
    expect(app.shows("id:call-status-cursor:one")).toBe(false);
    await app.press("call-status-commit-message-current");
    expect(app.accessibility("call-selection-reason")?.name).toBe(setting);
    await app.keyboard.press("escape");
    await app.type("calls-search", label);
    await app.wait(200);
    expect(query(app)).toMatchObject({ source: "git_commit", search: label.toLowerCase(), routes: ["git_commit"] });
    await app.press("calls-export");
    expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
    expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["commit-message-current"]);
    await app.press("calls-export-dismiss");
    await app.clear("calls-search");
    await selectSource(app, "BYOK");
    expect(query(app).source).toBe("local_byok");
    expect(app.shows("id:call-status-commit-message-current")).toBe(false);
    await app.press("call-status-commit-message-legacy");
    expect(app.accessibility("call-selection-reason")?.name).toBe("—");
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("Agent Review has a localized source independent of Git commit, BYOK and model selection", async () => {
  for (const [locale, label, all, reason] of [
    ["zh-CN", "Agent 评审", "全部来源", "评审请求指定模型"],
    ["en-US", "Agent Review", "All sources", "Model specified in the review request"],
    ["pt-BR", "Revisão do agente", "Todas as origens", "Modelo especificado na solicitação de revisão"],
  ]) {
    const app = await desktop({
      "fixture.gitCommits": "yes",
      "fixture.identifiers": JSON.stringify({ id: "agent-review-one", conversationId: "", route: "agent_review" }),
      "fixture.selectionReason": "invocation_model",
    }, locale);
    await app.press("nav-calls");
    expect(app.texts().filter(text => text.endsWith(` · ${label}`))).toHaveLength(1);
    await selectSource(app, label);
    expect(query(app)).toMatchObject({ source: "agent_review", search: "", routes: [] });
    expect(app.accessibility("calls-source")?.value).toBe(label);
    expect(app.layout("calls-source")).toMatchObject({ hidden: false, clipped: false });
    expect(app.shows("id:call-status-commit-message-current")).toBe(false);
    expect(app.shows("id:call-status-commit-message-legacy")).toBe(false);
    await app.press("call-status-agent-review-one");
    expect(app.accessibility("call-selection-reason")?.name).toBe(reason);
    await app.keyboard.press("escape");
    await selectSource(app, all);
    await app.type("calls-search", label);
    await app.wait(200);
    expect(query(app)).toMatchObject({ source: null, search: label.toLowerCase(), routes: ["agent_review"] });
    await app.press("calls-export");
    expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
    expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["agent-review-one"]);
  }
});

test("the source filters before paging and export includes all matching pages and legacy inference", async () => {
  const app = await desktop({ "fixture.history": "103", "fixture.windowCalls": "yes" });
  await app.press("nav-calls");
  await app.press("Next page");
  await selectSource(app, "Cursor inference");
  expect(query(app)).toMatchObject({ source: "cursor_inference", page: 1, search: "", routes: [] });
  expect(app.texts()).toContain("1–20 of 36");
  expect(app.shows("id:call-status-sample-1")).toBe(true);
  expect(app.shows("id:call-status-sample-0")).toBe(false);
  await app.press("Next page");
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
  const ids = JSON.parse(app.storage()["fixture.exportIds"]);
  expect(ids).toHaveLength(36);
  expect(ids).toContain("sample-1");
  expect(ids).not.toContain("sample-0");
  expect(ids).toContain("one");
  expect(ids).toContain("call-103");
  await app.press("calls-export-dismiss");
  await app.press("refresh");
  await app.press("nav-models");
  await app.press("nav-calls");
  expect(app.texts()).toContain("21–36 of 36");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-calls");
  expect(query(app)).toMatchObject({ source: "cursor_inference", page: 2 });
  expect(app.accessibility("calls-source")?.value).toBe("Cursor inference");
  await selectSource(app, "All sources");
  expect(query(app)).toMatchObject({ source: null, page: 1 });
  expect(app.texts()).toContain("1–20 of 105");
});

test("exact source, localized text search, status and overview scope intersect for both reads and export", async () => {
  const app = await desktop({ "fixture.windowCalls": "yes" }, "zh-CN");
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  await app.press("overview-calls-completed");
  const scope = query(app).scope;
  expect(scope.modelIds).toEqual(["alpha"]);
  await selectSource(app, "Cursor 推理");
  await app.type("calls-search", "shared");
  await app.wait(200);
  expect(query(app)).toMatchObject({ source: "cursor_inference", status: "completed", scope, search: "shared", routes: [] });
  expect(app.shows("id:call-status-sample-1")).toBe(true);
  expect(app.shows("id:call-status-sample-0")).toBe(false);
  expect(app.shows("id:call-status-one")).toBe(false);
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toEqual(query(app));
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["sample-1"]);
  await app.clear("calls-search");
  await app.type("calls-search", "Cursor 推理");
  await app.wait(200);
  expect(query(app).routes).toEqual(["cursor_agents_window", "cursor_inference"]);
  expect(app.shows("id:call-status-one")).toBe(true);
  await selectSource(app, "Cursor 编辑器入口");
  expect(app.texts()).toContain("没有符合条件的调用");
  await app.press("calls-clear-scope");
  expect(query(app)).toMatchObject({ source: "cursor_editor", status: "completed", scope: null, search: "cursor 推理" });
  await app.press("calls-reset");
  expect(query(app)).toMatchObject({ source: null, status: "all", scope: null, search: "", routes: [] });
});

test("each source is distinct and overview links replace previous source filters", async () => {
  const app = await desktop({ "fixture.windowCalls": "yes" });
  await app.press("nav-settings");
  await app.press("settings-test");
  await app.press("settings-send");
  await app.press("nav-calls");
  for (const [title, source, id] of [
    ["Cursor editor route", "cursor_editor", "sample-0"], ["Model test", "model_test", "test-1"],
    ["BYOK", "local_byok", "three"], ["API", "external_api", "two"],
  ]) {
    await selectSource(app, title);
    expect(query(app).source).toBe(source);
    expect(app.texts()).toContain("1–1 of 1");
    expect(app.shows(`id:call-status-${id}`)).toBe(true);
  }
  await selectSource(app, "Cursor");
  expect(query(app).source).toBe("cursor_official");
  expect(app.texts()).toContain("No matching requests");
  await app.press("calls-reset");
  expect(query(app).source).toBeNull();
  for (const link of ["overview-view-calls", "overview-calls-completed"]) {
    await selectSource(app, "API");
    await app.press("nav-overview");
    await app.press(link);
    expect(query(app).source).toBeNull();
    expect(app.shows("id:call-status-one")).toBe(true);
  }
});

test("official Cursor traces do not belong to a local model even with the same model name", async () => {
  const app = await desktop({ "fixture.windowCalls": "yes", "fixture.official": "yes" });
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  await app.press("overview-view-calls");
  await selectSource(app, "Cursor");
  expect(app.texts()).toContain("No matching requests");
  await app.press("calls-clear-scope");
  expect(app.texts()).toContain("1–1 of 1");
  expect(app.shows("id:call-status-cursor:one")).toBe(true);
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["cursor:one"]);
});

test("the minimum window distinguishes the editor route from inference in every locale", async () => {
  for (const [locale, source, all, inference, editorRoute, callId] of [
    ["zh-CN", "来源", "全部来源", "Cursor 推理", "Cursor 编辑器入口", "调用 ID"],
    ["en-US", "Source", "All sources", "Cursor inference", "Cursor editor route", "call ID"],
    ["pt-BR", "Origem", "Todas as origens", "Inferência do Cursor", "Rota do editor Cursor", "ID da chamada"],
  ]) {
    const app = await desktop({}, locale);
    await app.press("overview-view-calls");
    for (const selector of ["page-title", "calls-source", "calls-search", "calls-filter-interrupted", "calls-export", "calls-scope", "calls-list", "calls-range"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.accessibility("calls-source")).toMatchObject({ name: source, value: all });
    expect(app.accessibility("calls-search")?.name).toContain(callId);
    await app.press("calls-source");
    expect(app.texts().filter(text => text === inference)).toHaveLength(1);
    expect(app.texts().join(" ")).not.toContain("Agents Window");
    await app.press(inference);
    expect(app.accessibility("calls-source")?.value).toBe(inference);
    expect(query(app).source).toBe("cursor_inference");
    await selectSource(app, editorRoute);
    expect(app.accessibility("calls-source")?.value).toBe(editorRoute);
    expect(app.layout("calls-source")).toMatchObject({ hidden: false, clipped: false });
    expect(query(app).source).toBe("cursor_editor");
  }
});

test("minimum request log fits the search hint, running status and aligned token columns", async () => {
  for (const [locale, status, running, input, output, search] of [
    ["zh-CN", "状态", "进行中", "输入 Token", "输出 Token", "搜索模型、来源、调用 ID 或会话 ID"],
    ["en-US", "Status", "In progress", "Input tokens", "Output tokens", "Search by model, source, call ID, or session ID"],
    ["pt-BR", "Status", "Em andamento", "Tokens de entrada", "Tokens de saída", "Modelo, origem, ID da chamada ou da sessão"],
  ]) {
    const app = await desktop({}, locale);
    await app.press("nav-calls");
    const layout = (selector: string) => {
      const bounds = app.layout(selector)!;
      expect(bounds).toMatchObject({ hidden: false, clipped: false });
      return bounds;
    };
    expect(app.accessibility("calls-search")?.name).toBe(search);
    expect(layout("calls-search").width).toBeGreaterThanOrEqual(348);
    expect(layout("page-title").width).toBeGreaterThanOrEqual(200);
    expect(layout("text:alpha-1").width).toBeGreaterThanOrEqual(100);
    const statusColumn = layout(`text:${status}`);
    expect(statusColumn.width).toBeGreaterThanOrEqual(114);
    expect(layout("call-status-three").x).toBe(statusColumn.x);
    expect(app.accessibility("call-status-three")?.name).toContain(running);
    for (const [heading, value, minimum] of [[input, locale === "pt-BR" ? "1.280" : "1,280", 105], [output, "80", 91]] as const) {
      const column = layout(`text:${heading}`);
      const cell = layout(`calls-list >> text:${value}`);
      expect(column.width).toBeGreaterThanOrEqual(minimum);
      expect(cell.x + cell.width).toBe(column.x + column.width);
    }
  }
});
