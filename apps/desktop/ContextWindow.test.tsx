import { expect, open, test } from "nsh/test";

async function calls(rows: Record<string, unknown>[], locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, network: {},
    storage: {
      "fixture.calls": JSON.stringify(rows.map(row => ({ conversationId: "", route: "cursor_inference", ...row }))),
      "fixture.attempts.one": JSON.stringify([{
        id: "first", number: 1, modelId: "alpha-1", protocol: "openai-chat", status: "completed",
        sendState: "response_received", maxOutputTokens: 8192,
      }]),
    },
  });
  await app.press("nav-calls");
  return app;
}

test("the recorded gateway context window and the sent output limit stay separate in all three minimum windows", async () => {
  for (const [locale, label, context, output] of [
    ["zh-CN", "网关上下文窗口（Token）", "131,072", "8,192"],
    ["en-US", "Gateway context window (tokens)", "131,072", "8,192"],
    ["pt-BR", "Janela de contexto do gateway (tokens)", "131.072", "8.192"],
  ]) {
    const app = await calls([{ id: "one", contextWindowTokens: 131072 }, { id: "legacy" }], locale);
    const reads = app.storage()["fixture.callReads"];
    await app.press("call-status-one");
    expect(app.texts()).toContain(label);
    expect(app.accessibility("call-context-window")?.name).toBe(context);
    for (const field of ["context-window", "request-parameters-hint", "estimated-cost"]) {
      expect(app.layout(`call-${field}`)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    await app.press("call-tab-attempts");
    expect(app.shows("call-context-window")).toBe(false);
    await app.press("attempt-1-details");
    expect(app.accessibility("attempt-1-output-limit")?.name).toBe(output);
    await app.press("call-tab-details");
    expect(app.accessibility("call-context-window")?.name).toBe(context);
    await app.keyboard.press("escape");
    await app.press("call-status-legacy");
    expect(app.accessibility("call-context-window")?.name).toBe("—");
    expect(app.storage()["fixture.callReads"]).toBe(reads);
    expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["one"]);
    expect(app.storage()["fixture.limitsReads"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("a gateway window is a call parameter even when no request was sent", async () => {
  const app = await calls([
    { id: "minimum", contextWindowTokens: 1, route: "model_test", status: "error", sendState: "failed_before_send" },
    { id: "maximum", contextWindowTokens: 2_147_483_647, route: "external_api" },
  ]);
  await app.press("call-status-minimum");
  expect(app.accessibility("call-context-window")?.name).toBe("1");
  await app.keyboard.press("escape");
  await app.press("call-status-maximum");
  expect(app.accessibility("call-context-window")?.name).toBe("2,147,483,647");
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
});

test("invalid or absent context is never inferred from usage or a recorded output limit", async () => {
  for (const contextWindowTokens of [undefined, null, 0, -1, 1.5, 2_147_483_648, "65536", true]) {
    const app = await calls([{ id: "one", contextWindowTokens, maxOutputTokens: 8192 }]);
    await app.press("call-status-one");
    expect(app.accessibility("call-context-window")?.name).toBe("—");
    expect(app.accessibility("call-total-tokens")?.name).toBe("1,360");
    if (contextWindowTokens === undefined) {
      await app.press("call-tab-attempts");
      await app.press("attempt-1-details");
      expect(app.accessibility("attempt-1-output-limit")?.name).toBe("8,192");
      await app.press("call-tab-details");
      expect(app.accessibility("call-context-window")?.name).toBe("—");
    }
  }
});

test("official Cursor traces never show a gateway context window even when a value was supplied", async () => {
  const app = await calls([{ id: "cursor:one", route: "cursor_official", contextWindowTokens: 65536 }]);
  await app.press("id:call-status-cursor:one");
  expect(app.accessibility("call-context-window")?.name).toBe("—");
  expect(app.texts()).not.toContain("65,536");
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
});
