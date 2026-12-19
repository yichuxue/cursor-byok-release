import { expect, open, test, type App } from "nsh/test";

function desktop(sample: "metricSamples" | "metricPartial", locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", locale, width: 820, height: 558, clock: {}, network: {},
    storage: { [`fixture.${sample}`]: "yes" },
  });
}

async function openUsage(app: App, id: string) {
  const reads = app.storage()["fixture.callReads"];
  await app.press(`id:call-status-${id}`);
  expect(app.shows("call-requested")).toBe(true);
  await app.press("call-tab-usage");
  expect(app.shows("call-requested")).toBe(false);
  expect(app.layout("call-usage")).toMatchObject({ hidden: false, clipped: false });
  expect(app.storage()["fixture.callReads"]).toBe(reads);
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
}

function checkUsage(app: App, values: Record<string, string>) {
  for (const [field, value] of Object.entries(values)) {
    const selector = `call-usage-${field}`;
    expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility(selector)?.name).toBe(value);
  }
}

async function revealUsage(app: App, selector: string) {
  const target = app.layout(selector)!;
  const viewport = app.layout("call-usage")!;
  if (target.clipped) await app.scroll("call-usage", Math.ceil(target.y + target.height - viewport.y - viewport.height));
  expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
}

test("usage and details label the recorded total without assuming who calculated it", async () => {
  for (const [locale, title, label, explanation] of [
    ["zh-CN", "用量", "记录总量", "网关根据输入和输出计算"],
    ["en-US", "Usage", "Recorded total", "calculated by the gateway"],
    ["pt-BR", "Uso", "Total registrado", "calculado pelo gateway"],
  ]) {
    const app = await desktop("metricSamples", locale);
    await app.press("overview-metric-cache_hit");
    await openUsage(app, "known");
    expect(app.accessibility("call-tab-usage")).toMatchObject({ name: title, selected: true });
    for (const tab of ["details", "usage", "attempts", "identifiers"]) {
      const selector = `call-tab-${tab}`;
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
      expect(app.layout(`${selector} >> text:${app.accessibility(selector)?.name}`)?.height).toBeLessThan(24);
    }
    checkUsage(app, {
      total: "100", "reported-total": "100", "reported-input": "80", fresh: "64",
      "cache-read": "16", "cache-write": "0", output: "20", "hit-rate": "20.0%",
    });
    expect(app.texts()).toContain(label);
    expect(app.accessibility("call-usage-hint")?.name).toContain(explanation);
    await revealUsage(app, "call-usage-cache-hint");
    expect(app.texts().join(" ")).not.toContain("%{");
    await app.press("call-tab-details");
    expect(app.texts()).toContain(label);
    expect(app.accessibility("call-total-tokens")?.name).toBe("100");
    expect(app.shows("call-usage")).toBe(false);
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  }
});

test("usage shows the call's saved rates even without an output count or send attempts in all three languages", async () => {
  for (const [locale, title, reason] of [
    ["zh-CN", "调用时单价 · USD / 百万 Token", "缺少有效的输出 Token 数，无法估价。"],
    ["en-US", "Rates at call time · USD per million tokens", "A valid output token count is needed to estimate the cost."],
    ["pt-BR", "Preços na chamada · USD por milhão de tokens", "Para estimar o custo, é preciso saber quantos tokens de saída foram usados."],
  ]) {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", locale, width: 820, height: 558, clock: {}, network: {},
      storage: { "fixture.calls": JSON.stringify([{
        id: "original", conversationId: "", route: "cursor_inference", totalTokens: 135, inputTokens: 120, freshInputTokens: 40,
        outputTokens: -1, cacheReadTokens: 80, cacheWriteTokens: null, estimatedCostUsd: -1,
        inputPerMillion: 0, outputPerMillion: 7.5, cacheReadPerMillion: 0.25, cacheWritePerMillion: 1.75,
      }]) },
    });
    await app.press("nav-calls");
    await openUsage(app, "original");
    checkUsage(app, { total: "135", output: "—" });
    await revealUsage(app, "call-usage-cost-hint");
    checkUsage(app, {
      rates: title, "input-price": "0", "output-price": "7.5", "cacheRead-price": "0.25", "cacheWrite-price": "1.75",
      cost: "—", "cost-hint": reason,
    });
    expect(app.texts().some(text => /\b(log|pricing)\.[a-z]|%\{/.test(text))).toBe(false);
    for (const key of ["priceReads", "globalPriceReads", "attemptReads", "tests"]) expect(app.storage()[`fixture.${key}`]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("saved estimates distinguish free calls, missing rates, incomplete usage and official traces", async () => {
  const unpriced = {
    conversationId: "", route: "cursor_inference", totalTokens: null, inputTokens: 2, freshInputTokens: 2,
    outputTokens: 1, cacheReadTokens: null, cacheWriteTokens: null, estimatedCostUsd: -1,
    inputPerMillion: null, outputPerMillion: null, cacheReadPerMillion: null, cacheWritePerMillion: null,
  };
  const free = { ...unpriced, inputPerMillion: 0, outputPerMillion: 0, cacheReadPerMillion: 0, cacheWritePerMillion: 0 };
  const unknown = { ...unpriced, inputTokens: -1, freshInputTokens: null, outputTokens: -1 };
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", locale: "en-US", width: 820, height: 558, clock: {}, network: {},
    storage: { "fixture.calls": JSON.stringify([
      { ...free, id: "free", estimatedCostUsd: 0 },
      { ...unpriced, id: "unpriced" },
      { ...free, id: "invalid", freshInputTokens: null },
      { ...unknown, id: "total", totalTokens: 10 },
      { ...unknown, id: "cursor:official", route: "cursor_official" },
    ]) },
  });
  await app.press("nav-calls");
  for (const [id, price, cost, hint] of [
    ["free", "0", "$0.00", "Local estimate at call time. See your provider’s bill for actual charges."],
    ["unpriced", "—", "—", "No rates were saved for this call."],
    ["invalid", "0", "—", "A valid uncached input token count is needed to estimate the cost."],
    ["total", "—", "—", "No rates were saved for this call. Valid uncached input and output token counts are needed to estimate the cost."],
    ["cursor:official", "", "—", "Official Cursor traces do not include a local cost estimate."],
  ]) {
    await openUsage(app, id);
    await revealUsage(app, "call-usage-cost-hint");
    checkUsage(app, { cost, "cost-hint": hint });
    if (price) checkUsage(app, { "input-price": price, "output-price": price, "cacheRead-price": price, "cacheWrite-price": price });
    else expect(app.shows("call-usage-rates")).toBe(false);
    await app.keyboard.press("escape");
  }
});

test("recorded zero, absent values and a recorded total without components remain distinct", async () => {
  const app = await desktop("metricSamples");
  await app.press("nav-calls");
  await openUsage(app, "zero");
  checkUsage(app, {
    total: "0", "reported-total": "0", "reported-input": "0", fresh: "0", "cache-read": "0", output: "0", "hit-rate": "—",
  });
  await app.keyboard.press("escape");
  await openUsage(app, "missing");
  checkUsage(app, {
    total: "—", "reported-total": "—", "reported-input": "—", fresh: "—",
    "cache-read": "—", "cache-write": "—", output: "—", "hit-rate": "—",
  });
  expect(app.accessibility("call-usage-hint")?.name).toBe("No total available");
  await app.keyboard.press("escape");
  await openUsage(app, "total-1");
  checkUsage(app, { total: "10", "reported-total": "10", fresh: "—", "cache-read": "—", "cache-write": "—", output: "—" });
  expect(app.accessibility("call-usage-hint")?.name).toContain("uses the recorded total");
});

test("a recorded total wins over a different sum and a partial zero remains known", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", locale: "en-US", width: 820, height: 558, clock: {}, network: {},
    storage: {
      "fixture.metricSamples": "yes",
      "fixture.calls": JSON.stringify([
        { id: "reported", conversationId: "", route: "cursor_inference", totalTokens: 115,
          inputTokens: 80, freshInputTokens: 64, cacheReadTokens: 16, cacheWriteTokens: 0, outputTokens: 20 },
        { id: "partial-zero", conversationId: "", route: "cursor_inference", totalTokens: null,
          inputTokens: -1, freshInputTokens: null, cacheReadTokens: null, cacheWriteTokens: 0, outputTokens: -1 },
      ]),
    },
  });
  expect(app.accessibility("overview-metric-tokens")?.description).toBe("115*");
  await app.press("overview-metric-tokens");
  await openUsage(app, "reported");
  checkUsage(app, { total: "115", "reported-total": "115", fresh: "64", "cache-read": "16", output: "20" });
  expect(app.accessibility("call-usage-hint")?.name).toContain("uses the recorded total");
  await app.keyboard.press("escape");
  await openUsage(app, "partial-zero");
  checkUsage(app, { total: "0*", "reported-total": "—", fresh: "—", "cache-write": "0", output: "—" });
});

test("partial components reconcile to the overview without adding raw input or treating missing fields as zero", async () => {
  const app = await desktop("metricPartial");
  expect(app.accessibility("overview-metric-tokens")?.description).toBe("41*");
  await app.press("nav-calls");
  for (const [id, total, raw, fresh, read, write, output, rate] of [
    ["read-only", "2*", "—", "—", "2", "—", "—", "—"],
    ["write-only", "3*", "—", "—", "—", "3", "—", "—"],
    ["cache-only", "9*", "—", "—", "4", "5", "—", "—"],
    ["output-only", "6*", "—", "—", "—", "—", "6", "—"],
    ["anthropic", "13", "7", "7", "3", "1", "2", "30.0%"],
    ["overdrawn", "—", "3", "—", "—", "—", "—", "—"],
    ["input-only", "8*", "8", "8", "—", "—", "—", "—"],
  ]) {
    await app.clear("calls-search");
    await app.type("calls-search", id);
    await app.wait(200);
    await openUsage(app, id);
    checkUsage(app, {
      total, "reported-total": "—", "reported-input": raw, fresh,
      "cache-read": read, "cache-write": write, output, "hit-rate": rate,
    });
    expect(app.shows("call-usage-invalid-input")).toBe(id === "overdrawn");
    if (total.endsWith("*")) expect(app.accessibility("call-usage-hint")?.name).toContain("*");
    await app.keyboard.press("escape");
  }
});
