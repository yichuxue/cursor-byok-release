import type { Usage, UsageBucket } from "cursor-byok/native";
import { expect, open, test } from "nsh/test";

function overview(usage: Partial<Usage>, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: { time: Date.UTC(2026, 11, 17, 10) },
    storage: { "fixture.usage": JSON.stringify(usage), "fixture.history": String(usage.requests ?? 3) },
  });
}

const missingOutput: UsageBucket = {
  startMs: Date.UTC(2026, 11, 17), requests: 1, totalTokens: 135, unknownTotalCalls: 0, measuredCalls: 1,
  inputTokens: 40, cachedTokens: 80, cacheWriteTokens: 0, outputTokens: 0,
  inputCalls: 1, cacheReadCalls: 1, cacheWriteCalls: 0, outputCalls: 0, unknownUsageCalls: 1,
};

test("a recorded total remains exact when the provider omits output tokens", async () => {
  const app = await overview({ ...missingOutput, cacheHitRate: 80 / 120, cacheHitCalls: 1 });
  expect(app.accessibility("overview-total")?.name).toBe("135");
  expect(app.texts()).toContain("Prompt 120");
  expect(app.texts()).toContain("Cache reads 80");
  expect(app.texts()).toContain("Output —");
  expect(app.texts()).not.toContain("Output 15");
});

test("total coverage distinguishes a partial sum, measured zero, unknown totals and no requests", async () => {
  for (const [requests, totalTokens, unknownTotalCalls, measuredCalls, expected] of [
    [2, 135, 1, 1, "135*"],
    [1, 0, 0, 1, "0"],
    [2, 0, 1, 1, "0*"],
    [1, 0, 1, 0, "—"],
    [0, 0, 0, 0, "0"],
  ] as const) {
    const app = await overview({
      requests, totalTokens, unknownTotalCalls, measuredCalls, unknownUsageCalls: requests,
      inputTokens: 0, cachedTokens: 0, cacheWriteTokens: 0, outputTokens: 0,
      inputCalls: 0, cacheReadCalls: 0, cacheWriteCalls: 0, outputCalls: 0, cacheHitCalls: 0, cacheHitRate: null,
    });
    expect(app.accessibility("overview-total")?.name).toBe(expected);
    expect(app.texts()).toContain(requests ? "Prompt —" : "Prompt 0");
    expect(app.texts()).toContain(requests ? "Output —" : "Output 0");
    if (measuredCalls) {
      expect(app.texts()).not.toContain("No total available");
      expect(app.texts()).not.toContain("No usage in this period");
    }
  }
});

test("a single known zero component counts as a measurement without implying a known total", async () => {
  const app = await overview({
    requests: 1, totalTokens: 0, unknownTotalCalls: 1, measuredCalls: 1, unknownUsageCalls: 1,
    inputTokens: 0, cachedTokens: 0, cacheWriteTokens: 0, outputTokens: 0,
    inputCalls: 0, cacheReadCalls: 1, cacheWriteCalls: 0, outputCalls: 0, cacheHitCalls: 0, cacheHitRate: null,
  });
  expect(app.accessibility("overview-total")?.name).toBe("0*");
  expect(app.texts()).toContain("Prompt 0*");
  expect(app.texts()).toContain("Cache reads 0");
  expect(app.texts()).toContain("Output —");
});

test("trend and calendar readouts use each bucket's total and coverage", async () => {
  for (const [requests, unknownTotalCalls, total, reads] of [[1, 0, "135", "80"], [2, 1, "135*", "80*"]] as const) {
    const bucket = { ...missingOutput, requests, unknownTotalCalls, unknownUsageCalls: requests };
    const app = await overview({
      ...bucket, cacheHitRate: 80 / 120, cacheHitCalls: 1, series: [bucket],
      calendar: [{ startMs: bucket.startMs, totalTokens: bucket.totalTokens, measuredCalls: 1, unknownTotalCalls }],
    });
    expect(app.accessibility("overview-total")?.name).toBe(total);
    await app.hover("overview-trend");
    await app.waitUntil(() => !!app.accessibility("overview-trend")?.value, { timeout: 1000 });
    expect(app.accessibility("overview-trend")?.value).toBe(`12/17 · ${total} · ${reads}`);
    await app.hover("overview-heatmap");
    await app.waitUntil(() => !!app.accessibility("overview-heatmap")?.value, { timeout: 1000 });
    expect(app.accessibility("overview-heatmap")?.value).toBe(`2026-12-17 · ${total} tokens`);
  }
});

test("the calendar keeps singular, partial and unreported totals distinct in all three languages", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const unit = locale === "zh-CN" ? "Token" : "token";
    for (const [measuredCalls, unknownTotalCalls, expected] of [
      [1, 0, `1 ${unit}`], [1, 1, `1* ${unit}`], [0, 1, "—"],
    ] as const) {
      const calendar = [{ startMs: missingOutput.startMs, totalTokens: measuredCalls, measuredCalls, unknownTotalCalls }];
      const app = await overview({ calendar }, locale);
      await app.hover("overview-heatmap");
      await app.waitUntil(() => !!app.accessibility("overview-heatmap")?.value, { timeout: 1000 });
      expect(app.accessibility("overview-heatmap")?.value).toBe(`2026-12-17 · ${expected}`);
    }
  }
});

test("unpaired cache reads and input never imply a zero or perfect hit rate", async () => {
  for (const [inputTokens, cachedTokens] of [[0, 100], [100, 0], [100, 100]]) {
    const app = await overview({
      inputTokens, cachedTokens, inputCalls: inputTokens ? 1 : 0, cacheReadCalls: cachedTokens ? 1 : 0,
      cacheHitRate: null, cacheHitCalls: 0, unknownUsageCalls: 2,
    });
    expect(app.texts()).toContain(`Cache reads ${cachedTokens ? "100*" : "—"}`);
    expect(app.texts()).toContain("—");
    for (const label of ["High", "Moderate", "0.0%", "100.0%", "50.0%"]) expect(app.texts()).not.toContain(label);
  }
});

test("a partial hit rate uses the paired sample, not the independent subtotals", async () => {
  for (const [locale, reads] of [["zh-CN", "缓存读取"], ["en-US", "Cache reads"], ["pt-BR", "Leitura de cache"]]) {
    const app = await overview({
      inputTokens: 80, cachedTokens: 120, inputCalls: 1, cacheReadCalls: 2,
      cacheHitRate: 0.2, cacheHitCalls: 1, unknownUsageCalls: 2,
    }, locale);
    expect(app.texts()).toContain("20.0%*");
    expect(app.texts()).toContain("1/3");
    expect(app.texts()).toContain(`${reads} 120*`);
    expect(app.texts()).not.toContain("60.0%");
    expect(app.layout("overview-metrics")).toMatchObject({ hidden: false, clipped: false });
  }
});

test("missing output does not disqualify an explicitly reported cache hit or miss", async () => {
  for (const [inputTokens, cachedTokens] of [[0, 100], [100, 0]]) {
    const app = await overview({
      inputTokens, cachedTokens, outputTokens: 0, outputCalls: 0, cacheWriteCalls: 0,
      cacheHitRate: cachedTokens / 100, unknownUsageCalls: 3,
    });
    expect(app.texts()).toContain(cachedTokens ? "100.0%" : "0.0%");
    expect(app.texts()).toContain(cachedTokens ? "High" : "Moderate");
    expect(app.texts()).toContain(`Cache reads ${cachedTokens}`);
    expect(app.texts()).toContain("Output —");
  }
});

test("reported zero and absent cache reads remain distinct with a zero denominator", async () => {
  for (const [known, label] of [[0, "—"], [1, "0*"], [3, "0"]] as const) {
    const app = await overview({
      inputTokens: 0, cachedTokens: 0, cacheReadCalls: known, outputTokens: 0, outputCalls: 1,
      cacheHitRate: null, cacheHitCalls: known, unknownUsageCalls: 2,
    });
    expect(app.texts()).toContain(`Cache reads ${label}`);
    expect(app.texts()).toContain("Output 0*");
    expect(app.texts()).not.toContain("0.0%");
    expect(app.texts()).not.toContain("High");
    expect(app.texts()).not.toContain("Moderate");
  }
});
