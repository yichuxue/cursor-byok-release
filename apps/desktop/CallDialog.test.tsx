import { expect, open, test, type App } from "nsh/test";

const calls = [
  ...Array.from({ length: 21 }, (_, index) => ({
    id: `other-${index}`, conversationId: "shared", route: "cursor_inference", model: "other-model",
  })),
  { id: "one", conversationId: "shared", route: "cursor_inference", model: "alpha-1" },
];

function checkDetails(app: App, details: string, close: string) {
  expect(app.accessibility("call-details-dialog")?.role).toBe("dialog");
  expect(app.accessibility("call-details-close")).toMatchObject({ role: "button", name: close, disabled: false });
  expect(app.accessibility("call-tab-details")).toMatchObject({ name: details, selected: true });
  expect(app.accessibility("call-requested")?.name).toBe("alpha-1");
  for (const id of ["call-details-dialog", "call-details-close", "call-tab-details", "call-tab-usage", "call-tab-attempts", "call-tab-identifiers", "call-requested"]) {
    expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }
  for (const id of ["call-id", "call-usage", "call-attempts-list"]) expect(app.shows(id)).toBe(false);
}

for (const [locale, source, details, close] of [
  ["zh-CN", "Cursor 推理", "调用详情", "关闭"],
  ["en-US", "Cursor inference", "Call details", "Close"],
  ["pt-BR", "Inferência do Cursor", "Detalhes da chamada", "Fechar"],
]) {
  test(`call dialog restores the selected row and filtered page after every dismissal in ${locale} at 820×558`, async () => {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, clock: {}, network: {},
      storage: { "fixture.calls": JSON.stringify(calls) },
    });
    await app.press("nav-calls");
    await app.press("calls-source");
    await app.press(`role:option[${source}]`);
    await app.press("calls-filter-completed");
    await app.type("calls-search", "Shared");
    await app.waitFor("id:call-status-other-0");
    await app.press("calls-pagination >> text:2");
    await app.waitFor("id:call-status-one");
    const query = app.storage()["fixture.callQuery"];
    expect(JSON.parse(query)).toMatchObject({ source: "cursor_inference", search: "shared", status: "completed", page: 2 });
    expect(app.accessibility("call-status-one")).toMatchObject({ role: "button", disabled: false });
    expect(app.shows("call-details-dialog")).toBe(false);
    await app.press("call-status-one");
    checkDetails(app, details, close);
    for (const [tab, content, dismiss, reopen] of [
      ["usage", "call-usage", "button", "enter"],
      ["identifiers", "call-id", "escape", "space"],
      ["attempts", "call-attempts-list", "backdrop", "enter"],
    ]) {
      await app.press(`call-tab-${tab}`);
      await app.waitFor(`id:${content}`);
      expect(app.accessibility(`call-tab-${tab}`)?.selected).toBe(true);
      expect(app.layout("call-details-close")).toMatchObject({ hidden: false, clipped: false });
      if (dismiss === "button") await app.press("call-details-close");
      else if (dismiss === "escape") await app.keyboard.press("escape");
      else await app.press("call-details-backdrop", { position: { x: 8, y: 8 } });
      await app.waitFor("id:call-details-dialog", { state: "gone" });
      expect(app.shows(content)).toBe(false);
      expect(app.accessibility("calls-source")?.value).toBe(source);
      expect(app.accessibility("calls-filter-completed")?.selected).toBe(true);
      expect(app.value("calls-search")).toBe("Shared");
      expect(app.storage()["fixture.callQuery"]).toBe(query);
      expect(app.shows("call-status-other-20")).toBe(true);
      expect(app.shows("call-status-other-0")).toBe(false);
      expect(app.layout("call-status-one")).toMatchObject({ hidden: false, clipped: false });
      await app.keyboard.press(reopen);
      checkDetails(app, details, close);
    }
    await app.press("call-details-close");
    expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["one"]);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  });
}

test("Calls filters, tabs, scope button, pagination, selects and error badge preserve selected styling on hover/focus", async () => {
  const expected = {
    dark: { selected: "#23262dff", accent: "#103026ff", mutedBg: "#1b1d22ff", hover: "#f4f4f50f", foreground: "#f4f4f5ff", muted: "#8e939eff", primary: "#34d399ff" },
    light: { selected: "#ffffffff", accent: "#e6f5efff", mutedBg: "#f0f0f2ff", hover: "#18181b0f", foreground: "#18181bff", muted: "#63636eff", primary: "#047857ff" },
  } as const;
  for (const scheme of ["dark", "light"] as const) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 960, height: 640, locale: "en-US", colorScheme: scheme, clock: {}, network: {},
      storage: { "fixture.calls": JSON.stringify([{ id: "err-row", conversationId: "shared", route: "external_api", model: "beta-2", status: "error" }, ...calls]) },
    });
    await app.press("nav-calls");

    // 1. calls-filter-* capsule: hovering active keeps selected bg, hovering inactive shows subtle tint + brightened label, zero layout jitter.
    const filterIds = ["calls-filter-all", "calls-filter-running", "calls-filter-completed", "calls-filter-error", "calls-filter-cancelled", "calls-filter-interrupted"] as const;
    const before = filterIds.map(id => app.layout(id));
    await app.hover("calls-filter-all");
    expect(app.viewStyle("calls-filter-all")?.backgroundColor).toBe(expected[scheme].selected);
    expect(app.spanStyle("id:calls-filter-all >> text:All").color).toBe(expected[scheme].foreground);
    await app.hover("calls-filter-completed");
    expect(app.viewStyle("calls-filter-completed")?.backgroundColor).toBe(expected[scheme].hover);
    expect(app.spanStyle("id:calls-filter-completed >> text:Completed").color).toBe(expected[scheme].foreground);
    await app.press("calls-filter-completed");
    expect(app.viewStyle("calls-filter-completed")?.backgroundColor).toBe(expected[scheme].selected);
    expect(filterIds.map(id => app.layout(id))).toEqual(before);
    await app.press("calls-filter-all");

    // SendStatus error badge: inner Text has no double-composited backgroundColor.
    expect(app.viewStyle("call-status-err-row")?.backgroundColor).toBeDefined();
    expect(app.viewStyle("id:call-status-err-row >> text:Failed")?.backgroundColor).toBeUndefined();

    // 2. calls-edit-scope keeps bg-accent when hovered while a scope is active.
    await app.press("calls-edit-scope");
    await app.press("range-model-alpha");
    await app.press("range-apply");
    await app.hover("calls-edit-scope");
    expect(app.accessibility("calls-edit-scope")?.selected).toBe(true);
    expect(app.viewStyle("calls-edit-scope")?.backgroundColor).toBe(expected[scheme].accent);
    await app.press("calls-clear-scope");

    // 3. Pagination selected page keeps bg-accent when hovered (while inactive page hovers to muted).
    await app.hover("calls-pagination >> text:2");
    expect(app.viewStyle("calls-pagination >> role:button[2]")?.backgroundColor).toBe(expected[scheme].mutedBg);
    await app.hover("calls-pagination >> text:1");
    expect(app.viewStyle("calls-pagination >> role:button[1]")?.backgroundColor).toBe(expected[scheme].accent);

    // 4. Select items keep bg-accent when selected and hovered/focused (source, search mode, page size).
    for (const [trigger, selectedOption, otherOption] of [
      ["calls-source", "All sources", "Model test"],
      ["calls-search-mode", "All fields", "Exact call ID"],
      ["calls-page-size", "20 per page", "50 per page"],
    ] as const) {
      await app.press(trigger);
      await app.keyboard.press("down");
      expect(app.viewStyle(`role:option[${otherOption}]`)?.backgroundColor).toBe(expected[scheme].mutedBg);
      await app.keyboard.press("up");
      expect(app.viewStyle(`role:option[${selectedOption}]`)?.backgroundColor).toBe(expected[scheme].accent);
      await app.hover(`role:option[${otherOption}]`);
      await app.wait(20);
      expect(app.viewStyle(`role:option[${otherOption}]`)?.backgroundColor).toBe(expected[scheme].mutedBg);
      await app.hover(`role:option[${selectedOption}]`);
      await app.wait(20);
      expect(app.viewStyle(`role:option[${selectedOption}]`)?.backgroundColor).toBe(expected[scheme].accent);
      await app.keyboard.press("escape");
    }

    // 5. CallDialog call-tab-* tabs keep bg-accent on active hover and brighten inactive on hover.
    await app.press("call-status-other-0");
    await app.hover("call-tab-details");
    expect(app.viewStyle("call-tab-details")?.backgroundColor).toBe(expected[scheme].accent);
    await app.hover("call-tab-usage");
    expect(app.viewStyle("call-tab-usage")?.backgroundColor).toBe(expected[scheme].hover);
    expect(app.spanStyle("id:call-tab-usage >> text:Usage").color).toBe(expected[scheme].foreground);
    await app.press("call-tab-usage");
    expect(app.viewStyle("call-tab-usage")?.backgroundColor).toBe(expected[scheme].accent);
    await app.press("call-details-close");
  }
});
