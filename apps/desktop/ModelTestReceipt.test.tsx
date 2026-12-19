import { expect, open, test, type App } from "nsh/test";

const languages = [
  ["zh-CN", "模型测试详情", "关闭", "估计"],
  ["en-US", "Model test details", "Close", "estimated"],
  ["pt-BR", "Detalhes do teste do modelo", "Fechar", "estimado"],
];

function desktop(storage: Record<string, string> = {}, locale = "en-US", width = 820, height = 558) {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width, height, locale, storage, network: {}, clock: {}, clipboard: "unchanged",
  });
}

function attempt(status: "completed" | "error" | "cancelled") {
  return JSON.stringify([{
    id: "attempt-1", number: 1, modelId: "alpha-1", protocol: "openai-chat", status, destination: "north.invalid",
    maxOutputTokens: 8192,
    sendState: status === "cancelled" ? "send_started" : "response_received",
    httpStatus: status === "cancelled" ? null : status === "error" ? 503 : 200,
  }]);
}

async function runTest(app: App, page: "models" | "settings") {
  await app.press(`nav-${page}`);
  await app.press(page === "models" ? "models-test-alpha" : "settings-test");
  expect(app.shows(`${page}-test-details-alpha`)).toBe(false);
  await app.press(`${page}-send`);
}

function checkMetrics(app: App, first: string, unit = "tokens", suffix = "") {
  for (const [id, value] of [
    ["test-first-event", first], ["test-duration", "1250 ms"],
    ["test-output", `120 ${unit}${suffix}`], ["test-throughput", `96 ${unit}/s${suffix}`],
  ]) {
    expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility(id)?.name).toBe(value);
  }
}

async function checkAttemptDetails(app: App, locale: string) {
  const viewport = app.layout("call-attempts-list")!;
  const details = app.layout("attempt-1-details")!;
  const overflow = details.y + details.height - viewport.y - viewport.height;
  if (overflow > 0) await app.scroll("call-attempts-list", Math.ceil(overflow));
  expect(app.layout("attempt-1-details")).toMatchObject({ hidden: false, clipped: false });
  expect(app.accessibility("attempt-1-details")).toMatchObject({ role: "button", expanded: false });
  await app.press("attempt-1-details");
  expect(app.accessibility("attempt-1-details")?.expanded).toBe(true);
  for (const id of ["attempt-1-output-limit", "model-test-close"]) {
    expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
  }
  expect(app.shows("attempt-1-grant")).toBe(false);
  expect(app.accessibility("attempt-1-output-limit")?.name).toBe(locale === "pt-BR" ? "8.192" : "8,192");
}

function checkReads(app: App, ids: string[], tests = ["alpha"]) {
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(tests);
  expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(ids);
  expect(app.storage()["fixture.callQuery"]).toBeUndefined();
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  expect(app.clipboard()).toBe("unchanged");
  expect(app.requests()).toEqual([]);
}

test("the fixed text test discloses one possible charge and limits a pass to text replies", async () => {
  for (const [locale, confirmation, scope] of [
    ["zh-CN", "仅向供应商发送一次固定测试文本，可能产生费用。", "仅验证了文本响应，未测试工具调用、图片、上下文上限或 Cursor Agent。"],
    ["en-US", "This sends the provider one request with only a fixed text prompt. You may be charged.", "Only a text reply was verified. Tools, images, the context limit and Cursor Agent were not tested."],
    ["pt-BR", "O teste envia uma única solicitação ao provedor, só com texto fixo. Pode haver cobrança.", "Só a resposta em texto foi verificada. Ferramentas, imagens, limite de contexto e Cursor Agent não foram testados."],
  ]) {
    for (const page of ["models", "settings"]) {
      const app = await desktop({}, locale);
      await app.press(`nav-${page}`);
      await app.press(page === "models" ? "models-test-alpha" : "settings-test");
      expect(app.accessibility("test-confirmation")).toMatchObject({ role: "alert", name: confirmation });
      expect(app.layout("test-confirmation")).toMatchObject({ hidden: false, clipped: false });
      expect(app.layout(`${page}-send`)).toMatchObject({ hidden: false, clipped: false });
      expect(app.storage()["fixture.tests"]).toBeUndefined();
      await app.press(`${page}-send`);
      expect(app.shows("test-confirmation")).toBe(false);
      await app.press(`${page}-test-details-alpha`);
      expect(app.accessibility("test-metrics-hint")?.name).toContain(scope);
      expect(app.layout("test-metrics-hint")).toMatchObject({ hidden: false, clipped: false });
      checkReads(app, ["test-1"]);
    }
  }
});

test("both test results reveal the recorded output limit at minimum size in three languages", async () => {
  for (const [locale, title, close] of languages) {
    for (const page of ["models", "settings"] as const) {
      const app = await desktop({ "fixture.attempts.test-1": attempt("completed") }, locale);
      await runTest(app, page);
      const details = `${page}-test-details-alpha`;
      const history = `${page}-test-history-alpha`;
      for (const id of [details, history, page === "models" ? "models-dismiss" : "settings-test"]) {
        expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
      }
      expect(app.accessibility(details)).toMatchObject({ role: "button", disabled: false });
      expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
      await app.press(details);
      expect(app.accessibility("model-test-dialog")).toMatchObject({ role: "dialog", name: title });
      expect(app.accessibility("model-test-close")?.name).toBe(close);
      expect(app.accessibility("model-test-id")?.name).toBe("test-1");
      for (const id of ["model-test-close", "model-test-id", "call-attempts-list", "attempt-1-status"]) {
        expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
      }
      expect(app.accessibility("attempt-1-destination")?.name).toBe("north.invalid");
      checkMetrics(app, "80 ms", locale === "zh-CN" ? "Token" : "tokens");
      await checkAttemptDetails(app, locale);
      expect(app.texts().join(" ")).not.toContain("%{");
      await app.press("model-test-close");
      expect(app.shows("model-test-dialog")).toBe(false);
      expect(app.accessibility(`nav-${page}`)?.selected).toBe(true);
      expect(app.enabled(history)).toBe(true);
      checkReads(app, ["test-1"]);
    }
  }
});

test("the receipt stays readable and can be closed across desktop window sizes", async () => {
  for (const [width, height] of [[1120, 760], [960, 640], [1280, 900], [2048, 1200]]) {
    const app = await desktop({ "fixture.attempts.test-1": attempt("completed") }, "en-US", width, height);
    await runTest(app, "models");
    await app.press("models-test-details-alpha");
    for (const id of ["model-test-title", "model-test-id", "call-attempts-list", "attempt-1-status", "model-test-close"]) {
      expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("model-test-close");
    expect(app.shows("model-test-dialog")).toBe(false);
    expect(app.enabled("models-test-details-alpha")).toBe(true);
    checkReads(app, ["test-1"]);
  }
});

test("only output and rate carry the localized estimate marker when the first event is unknown", async () => {
  for (const [locale, , , estimated] of languages) {
    const app = await desktop({ "fixture.estimatedTest": "yes", "fixture.missingFirstEvent": "yes" }, locale);
    await runTest(app, "models");
    await app.press("models-test-details-alpha");
    checkMetrics(app, "—", locale === "zh-CN" ? "Token" : "tokens", ` (${estimated})`);
    expect(app.shows("call-attempts-empty")).toBe(true);
    await app.keyboard.press("escape");
    expect(app.shows("model-test-dialog")).toBe(false);
    expect(app.enabled("models-test-details-alpha")).toBe(true);
    checkReads(app, ["test-1"]);
  }
});

test("a receipt distinguishes singular, zero, unavailable and very low rates without rounding token counts", async () => {
  for (const [locale, outputTokens, durationMs, tokensPerSecond, output, rate] of [
    ["zh-CN", "1", 1000, 1, "1 Token", "1 Token/s"],
    ["en-US", "1", 1000, 1, "1 token", "1 token/s"],
    ["pt-BR", "1", 1000, 1, "1 token", "1 token/s"],
    ["en-US", "0", 200, 0, "0 tokens", "0 tokens/s"],
    ["pt-BR", "18446744073709551615", 0, null, "18446744073709551615 tokens", "—"],
    ["en-US", "1", 200000, 0.005, "1 token", "<0.01 tokens/s"],
  ] as const) {
    const app = await desktop({ "fixture.testMetrics": JSON.stringify({ outputTokens, durationMs, tokensPerSecond }) }, locale);
    await runTest(app, "models");
    await app.press("models-test-details-alpha");
    expect(app.accessibility("test-output")?.name).toBe(output);
    expect(app.accessibility("test-throughput")?.name).toBe(rate);
    for (const id of ["test-output", "test-throughput"]) expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
    checkReads(app, ["test-1"]);
  }
});

test("failed and canceled tests show their recorded attempts without success metrics", async () => {
  for (const [flag, status, label] of [["failed", "error", "Failed"], ["slow", "cancelled", "Canceled"]] as const) {
    const app = await desktop({ [`fixture.${flag}`]: "yes", "fixture.attempts.test-1": attempt(status) });
    await runTest(app, "settings");
    if (flag === "slow") {
      expect(app.shows("settings-test-details-alpha")).toBe(false);
      await app.press("settings-stop");
    }
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    await app.press("settings-test-details-alpha");
    expect(app.accessibility("model-test-id")?.name).toBe("test-1");
    expect(app.accessibility("attempt-1-status")?.name).toBe(label);
    expect(app.accessibility("attempt-1-http")?.name).toBe(flag === "failed" ? "503" : "—");
    for (const id of ["test-first-event", "test-duration", "test-output", "test-throughput", "test-metrics-hint"]) {
      expect(app.shows(id)).toBe(false);
    }
    await app.keyboard.press("escape");
    expect(app.enabled("settings-test-history-alpha")).toBe(true);
    checkReads(app, ["test-1"]);
  }
});

test("an early refusal without a call ID never reuses the last receipt", async () => {
  const app = await desktop();
  await runTest(app, "settings");
  expect(app.enabled("settings-test-details-alpha")).toBe(true);
  await app.press("nav-models");
  await app.press("models-test-beta");
  await app.host.send("testInProgress", true);
  expect(app.enabled("models-send")).toBe(true);
  await app.press("models-send");
  expect(app.texts()).toContain("Test failed");
  expect(app.enabled("models-test-history-beta")).toBe(true);
  expect(app.shows("models-test-details-beta")).toBe(false);
  expect(app.shows("models-test-details-alpha")).toBe(false);
  expect(app.shows("model-test-dialog")).toBe(false);
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  expect(app.requests()).toEqual([]);
});

test("retrying an attempt read keeps the original receipt and sends no additional model request", async () => {
  const app = await desktop({ "fixture.attemptsFailure": "yes", "fixture.attempts.test-1": attempt("completed") });
  await runTest(app, "models");
  await app.press("models-test-details-alpha");
  expect(app.shows("call-attempts-error")).toBe(true);
  expect(app.shows("call-attempts-empty")).toBe(false);
  expect(JSON.stringify([app.texts(), app.accessibility()])).not.toContain("fixture attempts failure");
  checkMetrics(app, "80 ms");
  checkReads(app, ["test-1"]);
  await app.press("call-attempts-retry");
  expect(app.shows("call-attempts-error")).toBe(false);
  expect(app.accessibility("model-test-id")?.name).toBe("test-1");
  expect(app.accessibility("attempt-1-http")?.name).toBe("200");
  checkMetrics(app, "80 ms");
  checkReads(app, ["test-1", "test-1"]);
});

test("a lookup from a closed window cannot populate a second test of the same model", async () => {
  const app = await desktop({ "fixture.slowAttempts": "test-1", "fixture.attempts.test-1": attempt("completed") });
  await runTest(app, "models");
  await app.press("models-test-details-alpha");
  expect(app.accessibility("model-test-id")).toMatchObject({ name: "test-1", busy: true });
  expect(app.shows("call-attempts-loading")).toBe(true);
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.shows("model-test-dialog")).toBe(false);
  checkReads(app, ["test-1"]);
  await runTest(app, "settings");
  await app.press("settings-test-details-alpha");
  expect(app.accessibility("model-test-id")?.name).toBe("test-2");
  expect(app.shows("call-attempts-empty")).toBe(true);
  await app.wait(800);
  expect(app.accessibility("model-test-id")?.name).toBe("test-2");
  expect(app.shows("call-attempts-empty")).toBe(true);
  expect(app.shows("attempt-1-destination")).toBe(false);
  checkReads(app, ["test-1", "test-2"], ["alpha", "alpha"]);
});
