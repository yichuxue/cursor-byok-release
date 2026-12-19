import { expect, open, test, type Platform } from "nsh/test";

async function identifiers(id: string, conversationId: string, route = "cursor_inference", locale = "en-US", platform: Platform = "macos") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform, width: 820, height: 558, locale, clipboard: "unchanged",
    storage: { "fixture.identifiers": JSON.stringify({ id, conversationId, route }) },
  });
  await app.press("overview-view-calls");
  await app.press(`id:call-status-${id}`);
  expect(app.shows("call-requested")).toBe(true);
  expect(app.shows("call-id")).toBe(false);
  await app.press("call-tab-identifiers");
  return app;
}

test("the localized tabs and session action fit the minimum window and selecting one ID never copies it", async () => {
  const id = "cursor-editor-7DB4ef11-9D66-4504-AA5b-1b108cd3f77A";
  const session = "Session_A4eB9:Run-0007";
  for (const [locale, callLabel, sessionLabel, select, hint] of [
    ["zh-CN", "调用 ID", "会话 ID", "全选", "选中一个 ID 后，使用系统的“复制”命令。"],
    ["en-US", "Call ID", "Session ID", "Select all", "Select an ID, then use your system’s Copy command."],
    ["pt-BR", "ID da chamada", "ID da sessão", "Selecionar tudo", "Selecione um ID e use o comando Copiar do sistema."],
  ]) {
    const app = await identifiers(id, session, "cursor_editor", locale);
    for (const selector of ["call-tab-details", "call-tab-attempts", "call-tab-identifiers", "call-id", "call-session-id", "call-id-select", "call-session-id-select", "call-session-history", "call-id-hint"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    for (const tab of ["details", "attempts", "identifiers"]) {
      const label = app.accessibility(`call-tab-${tab}`)?.name;
      expect(app.layout(`text:${label}`)?.height).toBeLessThan(24);
    }
    expect(app.texts()).toContain(hint);
    expect(app.accessibility("call-id")?.name).toBe(id);
    expect(app.accessibility("call-session-id")?.name).toBe(session);
    expect(app.accessibility("call-session-history")).toMatchObject({ role: "button", disabled: false });
    expect(app.accessibility("call-session-history")?.name).not.toContain("log.sessionHistory");
    expect(app.accessibility("call-id-select")).toMatchObject({ name: `${select} · ${callLabel}`, selected: false });
    expect(app.accessibility("call-session-id-select")?.name).toBe(`${select} · ${sessionLabel}`);
    await app.press("call-id-select");
    await app.hover("call-id-select");
    expect(app.accessibility("call-id-select")?.selected).toBe(true);
    expect(app.viewStyle("call-id-select")?.backgroundColor).toBe("#e6f5efff");
    expect(app.accessibility("call-id-hint")?.name).toContain(callLabel);
    expect(app.accessibility("call-id-hint")?.name).toContain("⌘C");
    expect(app.texts()).not.toContain(hint);
    expect(app.clipboard()).toBe("unchanged");
    await app.press("call-session-id-select");
    expect(app.accessibility("call-id-select")?.selected).toBe(false);
    expect(app.accessibility("call-session-id-select")?.selected).toBe(true);
    const selected = app.accessibility("call-id-hint")?.name;
    expect(selected).toContain(sessionLabel);
    expect(selected).not.toContain(callLabel);
    expect(selected).toContain("⌘C");
    expect(selected).not.toContain("%{");
    expect(app.layout("call-id-hint")).toMatchObject({ hidden: false, clipped: false });
    expect(app.clipboard()).toBe("unchanged");
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("session history closes the dialog and finds the exact unmodified ID across all sources and pages", async () => {
  const session = " Session_AbC%:42 ";
  const rows = Array.from({ length: 20 }, (_, index) => ({
    id: `older-${index}`, conversationId: `other-${index}`, route: "cursor_inference",
  }));
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", locale: "en-US", width: 820, height: 558, clock: {}, network: {}, clipboard: "unchanged",
    storage: { "fixture.calls": JSON.stringify([
      ...rows,
      { id: "selected", conversationId: session, route: "cursor_inference" },
      { id: "other-source", conversationId: session, route: "external_api", modelId: "beta", status: "error",
        inputTokens: -1, outputTokens: -1, totalTokens: null },
      { id: "trimmed", conversationId: session.trim(), route: "cursor_editor" },
      { id: "lowercase", conversationId: session.toLowerCase(), route: "local_byok" },
      { id: "placeholder", conversationId: session, route: "model_test" },
    ]) },
  });
  await app.press("range-custom");
  await app.press("range-model-alpha");
  await app.press("range-fourHours");
  await app.press("overview-metric-tokens");
  await app.press("calls-source");
  await app.press("Cursor inference");
  await app.press("calls-filter-completed");
  await app.press("calls-pagination >> text:2");
  const query = () => JSON.parse(app.storage()["fixture.callQuery"]);
  expect(query()).toMatchObject({ page: 2, source: "cursor_inference", status: "completed", scope: { modelIds: ["alpha"] }, metric: "tokens" });
  await app.press("call-status-selected");
  await app.press("call-tab-identifiers");
  await app.press("call-id-select");
  await app.press("call-session-history");
  expect(app.shows("call-tab-identifiers")).toBe(false);
  expect(app.shows("call-session-history")).toBe(false);
  await app.wait(200);
  expect(query()).toMatchObject({ search: session, searchMode: "session_id", routes: [], page: 1, source: null, status: "all", scope: null });
  expect(query().metric ?? null).toBe(null);
  expect(app.value("calls-search")).toBe(session);
  expect(app.shows("call-status-selected")).toBe(true);
  expect(app.shows("call-status-other-source")).toBe(true);
  for (const id of ["trimmed", "lowercase", "placeholder"]) expect(app.shows(`call-status-${id}`)).toBe(false);
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  expect(app.clipboard()).toBe("unchanged");
  expect(app.requests()).toEqual([]);
});

test("a full selection shows the desktop shortcut without accessing the clipboard", async () => {
  for (const platform of ["linux", "windows"] as const) {
    const app = await identifiers("Case-A", "", "local_byok", "en-US", platform);
    expect(app.accessibility("call-id-hint")?.name).not.toContain("Ctrl+C");
    await app.press("call-id-select");
    expect(app.accessibility("call-id-hint")?.name).toContain("Call ID");
    expect(app.accessibility("call-id-hint")?.name).toContain("Ctrl+C");
    expect(app.accessibility("call-id-hint")?.name).not.toContain("⌘C");
    expect(app.clipboard()).toBe("unchanged");
  }
});

test("session history preserves mixed Unicode whitespace surrounding a nonblank identifier", async () => {
  const session = "\u0085\uFEFFSession-A\uFEFF\u0085";
  const app = await identifiers("unicode", session);
  await app.press("call-session-history");
  await app.wait(200);
  expect(JSON.parse(app.storage()["fixture.callQuery"])).toMatchObject({ searchMode: "session_id", search: session, routes: [] });
  expect(app.shows("call-status-unicode")).toBe(true);
});

test("absent session IDs and request ID placeholders are not offered for selection", async () => {
  for (const [route, id, session] of [
    ["local_byok", "Empty", ""], ["cursor_editor", "Blank", "   "],
    ["local_byok", "NextLine", "\u0085"], ["cursor_official", "cursor:Blank", "\uFEFF\u0085\u3000\u00A0"],
    ["external_api", "external-api:Ab7", "external-api:Ab7"], ["model_test", "model-test-008", "not-a-session"],
    ["cursor_official", "cursor:Original", "Original"],
  ]) {
    const app = await identifiers(id, session, route);
    expect(app.accessibility("call-id")?.name).toBe(id);
    expect(app.texts()).toContain("No separate session ID was recorded.");
    expect(app.shows("call-session-id")).toBe(false);
    expect(app.shows("call-session-id-select")).toBe(false);
    expect(app.shows("call-session-history")).toBe(false);
    await app.press("call-id-select");
    await app.hover("call-id-select");
    expect(app.accessibility("call-id-select")?.selected).toBe(true);
    expect(app.viewStyle("call-id-select")?.backgroundColor).toBe("#e6f5efff");
    expect(app.clipboard()).toBe("unchanged");
  }
});

test("long identifiers scroll separately and selection never follows a tab or another record", async () => {
  const id = `cursor:${"aB3dE".repeat(96)}`;
  const session = `Thread-${"x9rQ2".repeat(96)}`;
  const app = await identifiers(id, session, "cursor_official");
  for (const [field, value] of [["call-id", id], ["call-session-id", session]]) {
    expect(app.accessibility(field)?.name).toBe(value);
    expect(app.layout(`${field}-scroll`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout(field)?.height).toBeGreaterThan(96);
    await app.scroll(`${field}-scroll`, 500);
    await app.press(`${field}-select`);
    expect(app.accessibility(`${field}-select`)?.selected).toBe(true);
  }
  expect(app.layout("call-id-hint")).toMatchObject({ hidden: false, clipped: false });
  await app.press("call-tab-details");
  await app.press("call-tab-identifiers");
  expect(app.accessibility("call-session-id-select")?.selected).toBe(false);
  expect(app.accessibility("call-id-hint")?.name).toBe("Select an ID, then use your system’s Copy command.");
  await app.press("call-id-select");
  expect(app.accessibility("call-id-hint")?.name).toContain("⌘C");
  await app.keyboard.press("escape");
  await app.press("call-status-two");
  expect(app.shows("call-requested")).toBe(true);
  await app.press("call-tab-identifiers");
  expect(app.accessibility("call-id")?.name).toBe("two");
  expect(app.accessibility("call-session-id")?.name).toBe("thread-b");
  expect(app.accessibility("call-id-select")?.selected).toBe(false);
  expect(app.accessibility("call-id-hint")?.name).toBe("Select an ID, then use your system’s Copy command.");
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  expect(app.clipboard()).toBe("unchanged");
});
