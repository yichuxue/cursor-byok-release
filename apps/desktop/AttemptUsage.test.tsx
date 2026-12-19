import type { CallAttempt } from "cursor-byok/native";
import { expect, open, test, type App } from "nsh/test";

const rates = { inputPerMillion: 3, outputPerMillion: 15, cacheReadPerMillion: 0.25, cacheWritePerMillion: 3.75 };
const usage = { inputTokens: 1280, freshInputTokens: 1200, cacheReadTokens: 64, cacheWriteTokens: 16, outputTokens: 80, reasoningTokens: 8, totalTokens: 1360 };
const failed = { id: "first", number: 1, status: "error", sendState: "failed_before_send", modelId: "initial-model", protocol: "anthropic" };
const completed = { id: "second", number: 2, status: "completed", sendState: "response_received", modelId: "retry-model", protocol: "openai-responses" };

async function attempts(rows: CallAttempt[], locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, network: {}, storage: { "fixture.attempts.one": JSON.stringify(rows) },
  });
  await app.press("nav-calls");
  await app.press("call-status-one");
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  await app.press("call-tab-attempts");
  return app;
}

function checkFields(app: App, number: number, values: Record<string, string>) {
  for (const [field, value] of Object.entries(values)) {
    const selector = `attempt-${number}-${field}`;
    expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility(selector)?.name).toBe(value);
  }
}

test("attempt details keep each model, protocol, timing and outcome separate in all three minimum windows", async () => {
  for (const [locale, title, firstByte, reason, outputLimit] of [
    ["zh-CN", "模型与响应详情", "首字节耗时", "达到输出上限", "请求输出上限（Token）"],
    ["en-US", "Model and response details", "Time to first byte", "Output limit reached", "Requested output limit (tokens)"],
    ["pt-BR", "Modelo e resposta", "Tempo até o 1º byte", "Limite de saída atingido", "Limite de saída solicitado (tokens)"],
  ]) {
    const reported = `retry-${"snapshot-".repeat(16)}2`;
    const app = await attempts([
      { ...failed, maxOutputTokens: 2048 },
      { ...completed, responseModelId: reported, ttfbMs: 0, ttftMs: 1234, finishReason: "length", maxOutputTokens: 8192 },
    ], locale);
    expect(app.accessibility("attempt-1-details")?.name).toContain(title);
    expect(app.accessibility("attempt-1-details")?.expanded).toBe(false);
    expect(app.shows("attempt-1-output-limit")).toBe(false);
    await app.press("attempt-1-details");
    checkFields(app, 1, {
      requested: "initial-model", reported: "—", protocol: "Anthropic", "output-limit": "—", "first-byte": "—", "first-text": "—", reason: "—",
    });
    await app.press("attempt-1-details");
    await app.scroll("call-attempts-list", 280);
    await app.press("attempt-2-details");
    expect(app.accessibility("attempt-2-details")?.expanded).toBe(true);
    expect(app.shows("attempt-1-requested")).toBe(false);
    expect(app.shows("attempt-1-output-limit")).toBe(false);
    expect(app.shows("attempt-2-input")).toBe(false);
    expect(app.texts()).toContain(firstByte);
    expect(app.texts()).toContain(outputLimit);
    expect(app.accessibility("attempt-2-output-limit")?.description).toBe(outputLimit);
    checkFields(app, 2, {
      requested: "retry-model", reported, protocol: "OpenAI Responses", "output-limit": locale === "pt-BR" ? "8.192" : "8,192",
      "first-byte": "0 ms", "first-text": "1.2 s", reason,
    });
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.storage()["fixture.limitsReads"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("an attempt canceled before sending shows the cancellation in all three minimum windows", async () => {
  for (const [locale, cancelled, phase] of [
    ["zh-CN", "已取消", "发送前已取消"],
    ["en-US", "Canceled", "Canceled before sending"],
    ["pt-BR", "Cancelada", "Cancelada antes do envio"],
  ]) {
    const app = await attempts([{ ...failed, status: "cancelled" }], locale);
    expect(app.accessibility("attempt-1-status")?.name).toBe(cancelled);
    expect(app.accessibility("attempt-1-phase")?.name).toBe(phase);
    expect(app.layout("attempt-1-phase")).toMatchObject({ hidden: false, clipped: false });
    expect(app.shows("attempt-1-error")).toBe(false);
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("a sent and then canceled attempt retains its requested limit even when usage is unknown", async () => {
  for (const [locale, cancelled] of [["zh-CN", "已取消"], ["en-US", "Canceled"], ["pt-BR", "Cancelada"]]) {
    const attempt = {
      ...failed, status: "cancelled", sendState: "send_started", maxOutputTokens: 2147483647, outputTokens: null,
      requestBody: "PRIVATE_ATTEMPT_INPUT", responseBody: "PRIVATE_ATTEMPT_OUTPUT",
    };
    const app = await attempts([attempt], locale);
    expect(app.accessibility("attempt-1-status")?.name).toBe(cancelled);
    await app.press("attempt-1-details");
    checkFields(app, 1, { "output-limit": locale === "pt-BR" ? "2.147.483.647" : "2,147,483,647", reason: "—" });
    expect(JSON.stringify([app.texts(), app.accessibility()])).not.toContain("PRIVATE_ATTEMPT_");
    await app.press("attempt-1-details");
    await app.press("attempt-1-usage");
    checkFields(app, 1, { output: "—", total: "—" });
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.storage()["fixture.limitsReads"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("attempt limits stay unknown without a recorded valid limit and evidence of sending", async () => {
  for (const maxOutputTokens of [undefined, null, 0, -1, 1.5, 2147483648]) {
    const app = await attempts([{ ...completed, number: 1, maxOutputTokens, outputTokens: 32, finishReason: "length" }]);
    await app.press("attempt-1-details");
    checkFields(app, 1, { "output-limit": "—", reason: "Output limit reached" });
    expect(app.storage()["fixture.limitsReads"]).toBeUndefined();
  }
  const app = await attempts([{ ...failed, sendState: "unknown", maxOutputTokens: 1024 }]);
  await app.press("attempt-1-details");
  checkFields(app, 1, { "output-limit": "—" });
});

test("a recorded one-token output limit is independent of zero output usage", async () => {
  const app = await attempts([{ ...completed, number: 1, maxOutputTokens: 1, outputTokens: 0 }]);
  await app.press("attempt-1-details");
  checkFields(app, 1, { "output-limit": "1" });
  await app.press("attempt-1-details");
  await app.press("attempt-1-usage");
  checkFields(app, 1, { output: "0" });
});

test("attempt details localize only known finish reasons and never show provider messages", async () => {
  for (const [finishReason, label] of [["stop", "Normal stop"], ["tool_use", "Tool call"], ["UNRECOGNIZED_PROVIDER_MESSAGE", "—"]]) {
    const app = await attempts([{ ...completed, number: 1, finishReason }]);
    await app.press("attempt-1-details");
    checkFields(app, 1, { reason: label });
    expect(app.texts().join(" ")).not.toContain("UNRECOGNIZED_PROVIDER_MESSAGE");
  }
});

test("official Cursor traces never look up a custom call's attempts even with a matching ID", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US",
    storage: { "fixture.official": "yes", "fixture.attempts.cursor:one": JSON.stringify([failed]) },
  });
  await app.press("nav-calls");
  await app.press("id:call-status-cursor:one");
  await app.press("call-tab-attempts");
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  expect(app.shows("call-attempts-empty")).toBe(true);
  expect(app.shows("call-attempts-list")).toBe(false);
});

test("attempt usage shows only the selected attempt's saved estimate and rates in all three minimum windows", async () => {
  for (const [locale, error, title, unit, reasoning] of [
    ["zh-CN", "配置错误", "用量和费用估算", "USD / 百万 Token", "推理 Token"],
    ["en-US", "Configuration error", "Usage and est. cost", "USD per million tokens", "Reasoning tokens"],
    ["pt-BR", "Erro de configuração", "Uso e custo estimado", "USD por milhão de tokens", "Tokens de raciocínio"],
  ]) {
    const app = await attempts([
      { ...failed, errorKind: "configuration", ...rates },
      { ...completed, ...usage, ...rates, estimatedCostUsd: 0.004876 },
    ], locale);
    expect(app.texts()).toContain(error);
    expect(app.accessibility("attempt-1-usage")?.name).toContain(`${title} · —`);
    await app.scroll("call-attempts-list", 280);
    expect(app.accessibility("attempt-2-usage")?.expanded).toBe(false);
    expect(app.accessibility("attempt-2-usage")?.name).toContain(`${title} · $0.004876`);
    expect(app.shows("attempt-2-input")).toBe(false);
    await app.press("attempt-2-usage");
    expect(app.accessibility("attempt-2-usage")?.expanded).toBe(true);
    expect(app.shows("attempt-1-input")).toBe(false);
    expect(app.texts()).toContain(unit);
    expect(app.texts()).toContain(reasoning);
    for (const field of ["usage", "unit", "cost"]) expect(app.layout(`attempt-2-${field}`)).toMatchObject({ hidden: false, clipped: false });
    checkFields(app, 2, {
      total: locale === "pt-BR" ? "1.360" : "1,360", input: locale === "pt-BR" ? "1.280" : "1,280",
      uncached: locale === "pt-BR" ? "1.200" : "1,200", cacheRead: "64", cacheWrite: "16", output: "80", reasoning: "8",
      "input-price": "3", "output-price": "15", "cacheRead-price": "0.25", "cacheWrite-price": "3.75",
    });
    await app.press("attempt-2-usage");
    expect(app.shows("attempt-2-input")).toBe(false);
    expect(app.layout("attempt-2-duration")).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    for (const key of ["priceReads", "tests", "discoveries"]) expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
});

test("partial attempt usage keeps absent fields unknown even when rates and an explicit zero were recorded", async () => {
  const app = await attempts([{ ...failed, ...rates, sendState: "response_received", inputTokens: 41, outputTokens: null,
    cacheReadTokens: 0, reasoningTokens: null, estimatedCostUsd: null, errorKind: "provider" }]);
  expect(app.texts()).toContain("Provider or connection error");
  await app.press("attempt-1-usage");
  expect(app.accessibility("attempt-1-usage")?.name).toContain("Usage and est. cost · —");
  checkFields(app, 1, { total: "—", input: "41", uncached: "—", cacheRead: "0", cacheWrite: "—", output: "—", reasoning: "—", "input-price": "3" });
  expect(app.texts()).toContain("Missing rates or usage prevent a cost estimate for this attempt.");
});

test("a recorded attempt total does not imply a known output or cost", async () => {
  const app = await attempts([{ ...completed, number: 1, inputTokens: 120, cacheReadTokens: 80, totalTokens: 135 }]);
  await app.press("attempt-1-usage");
  checkFields(app, 1, { total: "135", input: "120", cacheRead: "80", output: "—", reasoning: "—" });
  expect(app.accessibility("attempt-1-usage")?.name).toContain("Usage and est. cost · —");
});

test("unpriced attempts do not use current prices or the parent call estimate", async () => {
  const app = await attempts([{ ...completed, ...usage, number: 1, inputPerMillion: null, cacheWritePerMillion: null }]);
  await app.press("attempt-1-usage");
  expect(app.accessibility("attempt-1-usage")?.name).toContain("Usage and est. cost · —");
  checkFields(app, 1, { input: "1,280", output: "80", "input-price": "—", "output-price": "—", "cacheRead-price": "—", "cacheWrite-price": "—" });
  expect(app.storage()["fixture.priceReads"]).toBeUndefined();
});

test("reported zero usage, zero rates and a zero estimate stay distinct from missing data", async () => {
  const app = await attempts([{ ...completed, number: 1, totalTokens: 0, inputTokens: 0, freshInputTokens: 0, outputTokens: 0, cacheReadTokens: 0,
    cacheWriteTokens: 0, reasoningTokens: 0, inputPerMillion: 0, outputPerMillion: 0, cacheReadPerMillion: 0, cacheWritePerMillion: 0, estimatedCostUsd: 0 }]);
  await app.press("attempt-1-usage");
  expect(app.accessibility("attempt-1-usage")?.name).toContain("Usage and est. cost · $0.00");
  checkFields(app, 1, {
    total: "0", input: "0", uncached: "0", cacheRead: "0", cacheWrite: "0", output: "0", reasoning: "0",
    "input-price": "0", "output-price": "0", "cacheRead-price": "0", "cacheWrite-price": "0",
  });
});

test("local capacity limits explain the failure independently of send status in each minimum window", async () => {
  for (const [locale, sendState, phase, message] of [
    ["zh-CN", "failed_before_send", "发送前失败", "本地资源、队列长度或单个事件大小已达上限，调用无法继续。"],
    ["en-US", "send_started", "Sending started, response unrecorded", "The local gateway stopped the call because it reached a resource, queue length, or event size limit."],
    ["pt-BR", "response_received", "Resposta recebida, veja o resultado acima", "O gateway local interrompeu a chamada ao atingir um limite de recursos, de tamanho da fila ou de tamanho de evento."],
  ]) {
    const app = await attempts([{ ...failed, sendState, errorKind: "capacity" }], locale);
    expect(app.texts()).toContain(phase);
    expect(app.texts()).toContain(message);
    expect(app.layout("attempt-1-error")).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("attempt errors use fixed messages and never show unknown error text", async () => {
  for (const [errorKind, title] of [["model_revoked", "Model access revoked"], ["store", "Local storage error"], ["internal", "Internal error"]]) {
    const app = await attempts([{ ...failed, errorKind }]);
    expect(app.texts()).toContain(title);
  }
  for (const errorKind of ["UNRECOGNIZED_ATTEMPT_ERROR", "capacity: UNRECOGNIZED_ATTEMPT_ERROR"]) {
    const app = await attempts([{ ...failed, errorKind }]);
    expect(app.shows("attempt-1-error")).toBe(false);
    expect(app.texts().join(" ")).not.toContain("UNRECOGNIZED_ATTEMPT_ERROR");
  }
});
