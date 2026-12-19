import { expect, open, test, type App } from "nsh/test";

async function calls(locale = "en-US", storage?: Record<string, string>) {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, storage });
  await app.press("nav-calls");
  return app;
}

function checkParameters(app: App, effort: string, fast: string) {
  for (const field of ["tab-details", "total-tokens", "request-parameters", "reasoning-effort", "fast", "request-parameters-hint", "estimated-cost"]) {
    expect(app.layout(`call-${field}`)).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.accessibility("call-reasoning-effort")?.name).toBe(effort);
  expect(app.accessibility("call-fast")?.name).toBe(fast);
}

test("recorded request parameters distinguish none, an absent flag and unknowns in all three minimum windows", async () => {
  for (const [locale, title, effort, mode, marked, unmarked, hint] of [
    ["zh-CN", "本次请求参数", "推理强度", "快速模式", "有标记", "无标记", "仅反映请求记录，不代表服务商实际执行的档位。"],
    ["en-US", "Request parameters", "Reasoning effort", "Fast mode", "Flag present", "No flag", "As recorded in the request, not necessarily what the provider used."],
    ["pt-BR", "Parâmetros da solicitação", "Esforço de raciocínio", "Modo rápido", "Com indicação", "Sem indicação", "Os parâmetros registrados podem diferir dos usados pelo provedor."],
  ]) {
    const app = await calls(locale);
    const reads = app.storage()["fixture.callReads"];
    await app.press("call-status-one");
    expect(app.accessibility("call-total-tokens")?.name).toBe(locale === "pt-BR" ? "1.360" : "1,360");
    expect(app.accessibility("call-request-parameters")?.name).toBe(title);
    for (const text of [effort, mode, hint]) expect(app.texts()).toContain(text);
    checkParameters(app, "high", marked);
    await app.press("call-tab-identifiers");
    expect(app.shows("call-request-parameters")).toBe(false);
    await app.press("call-tab-details");
    checkParameters(app, "high", marked);
    await app.keyboard.press("escape");
    await app.press("call-status-two");
    expect(app.accessibility("call-total-tokens")?.name).toBe("—");
    checkParameters(app, "none", unmarked);
    await app.keyboard.press("escape");
    await app.press("call-status-three");
    checkParameters(app, "—", "—");
    expect(app.storage()["fixture.callReads"]).toBe(reads);
    for (const key of ["attemptReads", "priceReads", "tests", "discoveries"]) expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
});

test("other supported reasoning effort codes remain distinct without a recorded fast flag", async () => {
  for (const reasoningEffort of ["minimal", "low", "medium", "xhigh", "max"]) {
    const app = await calls("en-US", { "fixture.requestParameters": JSON.stringify({ reasoningEffort, fast: null }) });
    await app.press("call-status-one");
    checkParameters(app, reasoningEffort, "—");
  }
});

test("unrecognized parameter values are never displayed or treated as enabled", async () => {
  const parameters = { reasoningEffort: "UNRECOGNIZED_REQUEST_VALUE", fast: "false" };
  const app = await calls("en-US", { "fixture.requestParameters": JSON.stringify(parameters) });
  await app.press("call-status-one");
  checkParameters(app, "—", "—");
  expect(app.texts().join(" ")).not.toContain(parameters.reasoningEffort);
});

test("official Cursor traces do not infer missing parameters from a local call", async () => {
  const app = await calls("en-US", { "fixture.official": "yes" });
  await app.press("id:call-status-cursor:one");
  checkParameters(app, "—", "—");
  await app.press("call-tab-attempts");
  expect(app.shows("call-request-parameters")).toBe(false);
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
});
