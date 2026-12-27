import { expect, open, test, type App } from "nsh/test";

async function showIdentifiers(app: App, id: string) {
  await app.press(`id:call-status-${id}`);
  await app.press("call-tab-identifiers");
}

test("selecting a call or session ID changes the copy hint without writing to the clipboard", async () => {
  const id = "cursor:Run42:00000000000040008000000000000001";
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, clipboard: "unchanged",
    storage: { "fixture.identifiers": JSON.stringify({ id, conversationId: "Run42", route: "cursor_official" }) },
  });
  await app.press("nav-calls");
  await showIdentifiers(app, id);
  expect(app.accessibility("call-id")?.name).toBe(id);
  expect(app.accessibility("call-session-id")?.name).toBe("Run42");
  expect(app.shows("call-session-missing")).toBe(false);
  expect(app.accessibility("call-id-select")?.name).toBe("Select all · Call ID");
  expect(app.accessibility("call-session-id-select")?.name).toBe("Select all · Session ID");
  expect(app.accessibility("call-id-hint")?.name).toBe("Select an ID, then use your system’s Copy command.");

  await app.press("call-id-select");
  expect(app.accessibility("call-id-select")?.selected).toBe(true);
  expect(app.accessibility("call-session-id-select")?.selected).not.toBe(true);
  expect(app.accessibility("call-id-hint")?.name).toBe("Call ID selected. Press ⌘C to copy.");
  expect(app.clipboard()).toBe("unchanged");

  await app.press("call-session-id-select");
  expect(app.accessibility("call-id-select")?.selected).not.toBe(true);
  expect(app.accessibility("call-session-id-select")?.selected).toBe(true);
  expect(app.accessibility("call-id-hint")?.name).toBe("Session ID selected. Press ⌘C to copy.");
  expect(app.clipboard()).toBe("unchanged");
});

test("blank sessions, request ID placeholders and model tests leave only the call ID selectable", async () => {
  const calls = [
    { id: "empty", conversationId: "", route: "local_byok" },
    { id: "blank", conversationId: "\uFEFF\u0085\u3000", route: "cursor_editor" },
    { id: "same", conversationId: "same", route: "external_api" },
    { id: "cursor:Run42", conversationId: "Run42", route: "cursor_official" },
    { id: "model-test-42", conversationId: "Run42", route: "model_test" },
  ];
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "linux", width: 1120, height: 760, locale: "zh-CN", clock: {}, clipboard: "unchanged",
    storage: { "fixture.calls": JSON.stringify(calls) },
  });
  await app.press("nav-calls");
  for (const { id } of calls) {
    await showIdentifiers(app, id);
    expect(app.accessibility("call-id")?.name).toBe(id);
    expect(app.shows("call-session-missing")).toBe(true);
    expect(app.texts()).toContain("未记录独立的会话 ID。");
    expect(app.shows("call-session-id")).toBe(false);
    expect(app.shows("call-session-id-select")).toBe(false);
    expect(app.shows("call-session-history")).toBe(false);
    await app.press("call-id-select");
    expect(app.accessibility("call-id-hint")?.name).toBe("已选中调用 ID，按 Ctrl+C 复制。");
    expect(app.clipboard()).toBe("unchanged");
    await app.press("call-details-close");
  }
});

test("viewing session calls clears source and status filters and uses the exact session ID across routes", async () => {
  const conversationId = " Thread-A ";
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    storage: { "fixture.calls": JSON.stringify([
      { id: "api-request", conversationId, route: "external_api", status: "completed" },
      { id: "editor-request", conversationId, route: "cursor_editor", status: "error" },
      { id: "other-session", conversationId: "Thread-A", route: "external_api", status: "completed" },
    ]) },
  });
  await app.press("nav-calls");
  await app.press("calls-source");
  await app.press("API");
  await app.press("calls-filter-completed");
  const query = () => JSON.parse(app.storage()["fixture.callQuery"]);
  expect(query()).toMatchObject({ source: "external_api", status: "completed" });
  expect(app.shows("call-status-editor-request")).toBe(false);
  expect(app.shows("call-status-other-session")).toBe(true);

  await showIdentifiers(app, "api-request");
  await app.press("call-session-history");
  await app.wait(200);
  expect(app.shows("call-details-dialog")).toBe(false);
  expect(app.accessibility("calls-search-mode")?.value).toBe("Exact session ID");
  expect(app.value("calls-search")).toBe(conversationId);
  expect(query()).toMatchObject({
    searchMode: "session_id", search: conversationId, routes: [], status: "all", source: null, page: 1,
  });
  expect(app.shows("call-status-api-request")).toBe(true);
  expect(app.shows("call-status-editor-request")).toBe(true);
  expect(app.shows("call-status-other-session")).toBe(false);
});
