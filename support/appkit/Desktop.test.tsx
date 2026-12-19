import { expect, open, test, type App } from "nsh/test";

const pages = [
  ["overview", "overview-metrics", "overview-trend", "overview-composition", "overview-heatmap"],
  ["calls", "calls-list", "calls-search", "text:alpha-1"],
  ["models", "models-add", "models-default-alpha"],
  ["settings", "settings-scroll", "settings-language-system", "settings-theme-system"],
];

const languages = [
  {
    locale: "zh-CN", titles: ["数据概览", "调用明细", "Cursor 模型", "系统设置"], guide: "使用教程",
    recordingOff: "已关闭。", recordingScope: "状态和已知用量，不再新增 Cursor 官方追踪",
    priceButton: "设置全局单价", priceTitle: "全局单价", priceUnit: "USD / 百万 Token",
    callRates: "调用时单价", callPrice: "按调用时的本地单价估算，实际费用以服务商账单为准。",
    startupWindow: "显示主窗口", startupBackground: "后台运行", limits: "模型上限",
    startupHint: ["手动启动", "登录时启动", "托盘", "再次打开应用"],
    attempts: "发送尝试", close: "关闭",
    testTitle: "模型测试详情", testPassed: "测试成功", completed: "已完成",
    searchMode: "搜索方式", searchAll: "综合搜索", searchCall: "精确匹配调用 ID", searchSession: "精确匹配会话 ID",
    usage: "用量", recordedTotal: "记录总量", timeline: "时间线（本地时间）",
    outputLimit: "请求输出上限（Token）",
  },
  {
    locale: "en-US", titles: ["Overview", "Request log", "Models", "System settings"], guide: "User guide",
    recordingOff: "Detailed logging is off.", recordingScope: "status and known usage for local model calls. It creates no new official Cursor traces",
    priceButton: "Set global prices", priceTitle: "Global prices", priceUnit: "USD per million tokens",
    callRates: "Rates at call time", callPrice: "Local estimate at call time. See your provider’s bill for actual charges.",
    startupWindow: "Show window", startupBackground: "Run in background", limits: "Model limits",
    startupHint: ["manually", "at login", "tray", "open the app again"],
    attempts: "Send attempts", close: "Close",
    testTitle: "Model test details", testPassed: "Test passed", completed: "Completed",
    searchMode: "Search mode", searchAll: "All fields", searchCall: "Exact call ID", searchSession: "Exact session ID",
    usage: "Usage", recordedTotal: "Recorded total", timeline: "Timeline (local time)",
    outputLimit: "Requested output limit (tokens)",
  },
  {
    locale: "pt-BR", titles: ["Visão geral", "Registro de solicitações", "Modelos", "Configurações do sistema"], guide: "Guia de uso",
    recordingOff: "O registro detalhado está desativado.", recordingScope: "status e o uso conhecido das chamadas a modelos locais. Não cria novos rastreamentos de solicitações ao serviço oficial do Cursor",
    priceButton: "Definir preços globais", priceTitle: "Preços globais", priceUnit: "USD por milhão de tokens",
    callRates: "Preços na chamada", callPrice: "Estimativa local na hora da chamada. Confira a cobrança na fatura do provedor.",
    startupWindow: "Mostrar janela", startupBackground: "Em segundo plano", limits: "Limites do modelo",
    startupHint: ["inicialização manual", "fazer login", "bandeja", "abra o aplicativo novamente"],
    attempts: "Tentativas de envio", close: "Fechar",
    testTitle: "Detalhes do teste do modelo", testPassed: "Teste bem-sucedido", completed: "Concluída",
    searchMode: "Modo de busca", searchAll: "Todos os campos", searchCall: "ID exato da chamada", searchSession: "ID exato da sessão",
    usage: "Uso", recordedTotal: "Total registrado", timeline: "Linha do tempo (hora local)",
    outputLimit: "Limite de saída solicitado (tokens)",
  },
];

function visible(app: App, selector: string) {
  const frame = app.layout(selector);
  expect(frame).toMatchObject({ hidden: false, clipped: false });
  expect(frame?.width).toBeGreaterThan(0);
  expect(frame?.height).toBeGreaterThan(0);
  return frame!;
}

async function capture(app: App, name: string) {
  const image = await app.window("main").screenshot(`${name}.png`);
  expect(Array.from(image.slice(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);
}

function checkScrollbar(app: App, locale: string, title: string, container: string) {
  const label = locale === "zh-CN" ? `${title}滚动条` : locale === "pt-BR" ? `Barra de rolagem: ${title}` : `${title} scrollbar`;
  const viewport = visible(app, container);
  const bar = visible(app, `label:${label}`);
  expect(bar.x + bar.width).toBe(viewport.x + viewport.width);
  expect(bar.height).toBe(viewport.height);
  expect(app.viewStyle(`label:${label}`)?.effectiveOpacity).toBe(1);
}

async function checkOverviewMetrics(app: App) {
  for (const id of ["overview-metric-tokens", "overview-metric-cache_hit", "overview-metric-cost", "overview-view-calls"]) {
    visible(app, id);
    expect(app.accessibility(id)).toMatchObject({ role: "button", disabled: false });
  }
  await app.press("overview-metric-cost");
  await app.waitFor("id:calls-metric");
  expect(app.accessibility("nav-calls")?.selected).toBe(true);
  for (const id of ["calls-metric", "calls-metric-toggle", "calls-metric-clear", "calls-scope"]) visible(app, id);
  const scope = app.accessibility("calls-scope")!.name;
  const included = app.accessibility("calls-metric")!.name;
  expect(scope.length).toBeGreaterThan(0);
  expect(included.length).toBeGreaterThan(0);
  await app.press("calls-metric-toggle");
  visible(app, "calls-metric");
  expect(app.accessibility("calls-metric")!.name).not.toBe(included);
  expect(app.accessibility("calls-scope")?.name).toBe(scope);
  await app.press("calls-metric-clear");
  await app.waitFor("id:calls-metric", { state: "gone" });
  expect(app.shows("id:calls-metric-toggle")).toBe(false);
  expect(app.shows("id:calls-metric-clear")).toBe(false);
  visible(app, "calls-scope");
  expect(app.accessibility("calls-scope")?.name).toBe(scope);
  visible(app, "calls-clear-scope");
  await app.press("calls-clear-scope");
  await app.waitFor("id:calls-scope", { state: "gone" });
  await app.press("nav-overview");
  await app.waitFor("id:overview-metrics");
  expect(app.accessibility("nav-overview")?.selected).toBe(true);
}

async function checkGuide(app: App, language: typeof languages[number], suffix: string) {
  const { locale, guide } = language;
  const storage = app.storage();
  expect(app.shows("id:guide-dialog")).toBe(false);
  await app.press("status-help");
  await app.waitFor("id:guide-close");
  for (const id of ["guide-dialog", "guide-title", "guide-steps", "guide-step-1", "guide-close"]) {
    const frame = visible(app, id);
    expect(frame.x >= 0 && frame.y >= 0 && frame.x + frame.width <= 820 && frame.y + frame.height <= 558).toBe(true);
  }
  if (app.shows("id:guide-connection")) visible(app, "guide-connection");
  expect(app.accessibility("guide-title")?.name).toBe(guide);
  expect(app.enabled("guide-close")).toBe(true);
  await capture(app, `${locale}-guide${suffix}`);
  await app.keyboard.press("escape");
  await app.waitFor("id:guide-dialog", { state: "gone" });
  expect(app.accessibility("nav-calls")?.selected).toBe(true);
  visible(app, "calls-search");
  expect(app.storage()).toEqual(storage);
  expect(app.openedUrls()).toEqual([]);
  expect(app.requests()).toEqual([]);
  expect(app.dialogs()).toEqual([]);
}

async function checkSettings(app: App, language: typeof languages[number], name: string) {
  checkScrollbar(app, language.locale, language.titles[3], "settings-scroll");
  const top = visible(app, "settings-scroll").y;
  const initial = visible(app, "settings-language-system").y;
  async function reveal(panel: string) {
    const frame = app.layout(panel);
    if (frame?.clipped) await app.scroll("settings-scroll", Math.floor(frame.y - top));
    visible(app, panel);
  }

  await reveal("recording-panel");
  await app.waitUntil(() => app.enabled("recording-refresh"));
  visible(app, "recording-status");
  expect(app.accessibility("recording-status")?.name).toContain(language.recordingOff);
  expect(app.accessibility("recording-status")?.name).toContain(language.recordingScope);
  expect(app.shows("id:recording-disable")).toBe(false);

  await reveal("global-pricing-panel");
  visible(app, "global-pricing-open");
  expect(app.accessibility("global-pricing-open")).toMatchObject({ name: language.priceButton, disabled: false });
  await app.press("global-pricing-open");
  await app.waitFor("id:pricing-cacheWrite");
  expect(app.accessibility("role:dialog")?.name).toBe(language.priceTitle);
  expect(app.accessibility("pricing-unit")?.name).toBe(language.priceUnit);
  for (const id of ["global-pricing-hint", "pricing-unit", "pricing-scope", "pricing-save", "pricing-cancel"]) visible(app, id);
  for (const mode of ["inherit", "unknown", "custom"]) expect(app.shows(`id:pricing-${mode}`)).toBe(false);
  for (const [field, amount] of [["input", "3"], ["output", "15"], ["cacheRead", "0.3"], ["cacheWrite", "3.75"]]) {
    const id = `pricing-${field}`;
    visible(app, id);
    expect(app.enabled(id)).toBe(true);
    expect(app.value(id)).toBe(amount);
  }
  await capture(app, name);
  await app.press("pricing-cancel");
  await app.waitFor("role:dialog", { state: "gone" });
  expect(app.accessibility("nav-settings")?.selected).toBe(true);
  const storage = app.storage();
  expect(storage["fixture.globalPriceReads"]).toBe("1");
  for (const key of ["recordingWrites", "globalPriceWrites", "globalPriceSaved", "priceReads", "priceWrites"]) {
    expect(storage[`fixture.${key}`]).toBeUndefined();
  }

  await reveal("settings-startup-hint");
  for (const [id, label, checked] of [
    ["settings-startup-window", language.startupWindow, "true"],
    ["settings-startup-background", language.startupBackground, "false"],
  ]) {
    visible(app, id);
    expect(app.accessibility(id)).toMatchObject({ role: "radio", name: label, checked, disabled: false });
  }
  const hint = app.accessibility("settings-startup-hint")?.name;
  for (const phrase of language.startupHint) expect(hint).toContain(phrase);
  expect(app.storage()["settings.startup"]).toBeUndefined();

  await reveal("external-card");
  visible(app, "external-state");

  const offset = Math.floor(app.layout("settings-language-system")!.y - initial);
  if (offset < 0) await app.scroll("settings-scroll", offset);
  visible(app, "settings-language-system");
}

async function checkModelLimits(app: App, language: typeof languages[number], name: string) {
  const action = "models-limits-alpha";
  const title = `${language.limits} · North · Alpha · alpha-1`;
  const price = visible(app, "models-pricing-alpha");
  const limits = visible(app, action);
  const testModel = visible(app, "models-test-alpha");
  expect(price.x + price.width).toBeLessThanOrEqual(limits.x);
  expect(limits.x + limits.width).toBeLessThanOrEqual(testModel.x);
  expect(app.accessibility(action)).toMatchObject({ name: title, disabled: false });
  expect(app.storage()["fixture.limitsReads"]).toBeUndefined();
  await app.press(action);
  await app.waitFor("id:limits-context");
  expect(app.accessibility("role:dialog")?.name).toBe(title);
  for (const field of ["title", "context", "output", "scope", "hint", "cancel", "save"]) visible(app, `limits-${field}`);
  for (const [id, value] of [["limits-context", "131072"], ["limits-output", "8192"]]) {
    expect(app.value(id)).toBe("");
    await app.type(id, value);
    expect(app.value(id)).toBe(value);
  }
  await capture(app, name);
  await app.keyboard.press("escape");
  await app.waitFor("role:dialog", { state: "gone" });
  expect(app.accessibility("nav-models")?.selected).toBe(true);
  const reads = JSON.parse(app.storage()["fixture.limitsReads"]);
  expect(reads).toHaveLength(1);
  expect(reads[0].id).toBe("alpha");
  for (const key of ["limitsWrites", "limitsSaved", "tests"]) expect(app.storage()[`fixture.${key}`]).toBeUndefined();
}

async function checkModelTest(app: App, language: typeof languages[number], name: string) {
  await app.press("nav-models");
  await app.waitFor("id:models-test-alpha");
  await app.press("models-test-alpha");
  await app.waitFor("id:models-send");
  for (const id of ["test-stable-id", "test-recipient", "models-send"]) visible(app, id);
  expect(app.accessibility("test-recipient")?.name).toBe("https://north.invalid · North");
  expect(app.shows("id:models-test-details-alpha")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.press("models-send");
  await app.waitFor("id:models-test-details-alpha");
  visible(app, "models-test-details-alpha");
  expect(app.accessibility("models-test-details-alpha")).toMatchObject({ role: "button", name: language.testTitle, disabled: false });
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
  await app.press("models-test-details-alpha");
  await app.waitFor("id:attempt-1-status");
  expect(app.accessibility("model-test-dialog")).toMatchObject({ role: "dialog", name: language.testTitle });
  const unit = language.locale === "zh-CN" ? "Token" : "tokens";
  for (const [id, value] of [
    ["model-test-title", language.testTitle], ["model-test-status", language.testPassed], ["model-test-id", "test-1"],
    ["test-first-event", "80 ms"], ["test-duration", "1250 ms"], ["test-output", `120 ${unit}`], ["test-throughput", `96 ${unit}/s`],
    ["attempt-1-status", language.completed], ["attempt-1-destination", "north.invalid"], ["model-test-close", language.close],
  ]) {
    visible(app, id);
    expect(app.accessibility(id)?.name).toBe(value);
  }
  visible(app, "call-attempts-list");
  visible(app, "request-call-history");
  expect(app.shows("id:call-attempts-empty")).toBe(false);
  await capture(app, name);
  await app.press("model-test-close");
  await app.waitFor("id:model-test-dialog", { state: "gone" });
  expect(app.accessibility("nav-models")?.selected).toBe(true);
  expect(app.enabled("models-test-details-alpha")).toBe(true);
  expect(app.enabled("models-test-history-alpha")).toBe(true);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  const storage = app.storage();
  expect(JSON.parse(storage["fixture.tests"])).toEqual(["alpha"]);
  expect(JSON.parse(storage["fixture.attemptReads"])).toEqual(["test-1"]);
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  expect(app.dialogs()).toEqual([]);
}

async function checkSearchHint(app: App, mode: string) {
  const field = visible(app, "calls-search");
  const trigger = visible(app, "calls-search-mode");
  const text = app.accessibility("calls-search")!.name;
  expect(app.value("calls-search")).toBe("");
  expect(text.trim().length > 0 && !/[\r\n]/.test(text)).toBe(true);
  const key = `fixture.searchWidth.${mode}`;
  await app.host.send("measureSearchHint", { mode, text });
  await app.waitUntil(() => app.storage()[key] !== undefined);
  const width = Number(app.storage()[key]);
  const left = field.x + 1 + 10;
  const right = Math.min(trigger.x, field.x + field.width - 1 - (mode === "all" ? 40 : 128));
  expect(Number.isFinite(width) && width > 0).toBe(true);
  expect(Math.ceil(width) + 2).toBeLessThanOrEqual(right - left);
}

async function checkCallSearch(app: App, language: typeof languages[number]) {
  await app.press("nav-calls");
  await app.waitFor("id:call-status-one");
  visible(app, "calls-search-mode");
  expect(app.accessibility("calls-search-mode")).toMatchObject({ name: language.searchMode, value: language.searchAll });
  await checkSearchHint(app, "all");
  for (const [mode, title, value] of [["call_id", language.searchCall, "one"], ["session_id", language.searchSession, "thread-a"]]) {
    if (app.value("calls-search")) await app.clear("calls-search");
    await app.press("calls-search-mode");
    for (const option of [language.searchAll, language.searchCall, language.searchSession]) visible(app, `role:option[${option}]`);
    await app.press(`role:option[${title}]`);
    await app.waitFor("id:calls-id-required");
    for (const id of ["calls-search-mode", "calls-search", "calls-id-required"]) visible(app, id);
    expect(app.accessibility("calls-search-mode")?.value).toBe(title);
    expect(app.accessibility("calls-search")?.name).toBe(title);
    await checkSearchHint(app, mode);
    expect(app.enabled("calls-export")).toBe(false);
    await app.type("calls-search", value);
    await app.waitFor("id:call-status-one");
    expect(JSON.parse(app.storage()["fixture.callQuery"])).toMatchObject({ searchMode: mode, search: value, page: 1 });
    expect(app.shows("id:call-status-two")).toBe(false);
    expect(app.shows("id:call-status-test-1")).toBe(false);
  }
}

async function openCallDetails(app: App, language: typeof languages[number], trigger: string) {
  expect(app.shows("id:call-details-dialog")).toBe(false);
  visible(app, trigger);
  await app.press(trigger);
  await app.waitFor("id:call-details-dialog");
  const header = visible(app, "call-details-header");
  const body = visible(app, "call-details-body");
  const size = app.window("main").state()!.contentBounds.size;
  expect(visible(app, "call-details-dialog")).toMatchObject({ x: 0, y: 0, width: size.width, height: size.height });
  expect(visible(app, "call-details-backdrop")).toMatchObject({ x: 0, y: 0, width: size.width, height: size.height });
  expect(body.x).toBe(header.x);
  expect(body.width).toBe(header.width);
  expect(body.y).toBe(header.y + header.height);
  expect(body.width).toBeGreaterThanOrEqual(570);
  expect(body.height).toBeGreaterThanOrEqual(400);
  expect(Math.abs(header.x + header.width / 2 - size.width / 2)).toBeLessThanOrEqual(1);
  expect(Math.abs((header.y + body.y + body.height - size.height) / 2)).toBeLessThanOrEqual(1);
  visible(app, "call-details-close");
  expect(app.accessibility("call-details-close")).toMatchObject({ name: language.close, disabled: false });
  for (const tab of ["details", "usage", "attempts", "identifiers"]) visible(app, `call-tab-${tab}`);
  expect(app.accessibility("call-tab-details")?.selected).toBe(true);
}

async function closeCallDetails(app: App, trigger: string) {
  visible(app, "call-details-dialog");
  await app.keyboard.press("escape");
  await app.waitFor("id:call-details-dialog", { state: "gone" });
  await app.waitFor("id:call-details-backdrop", { state: "gone" });
  visible(app, trigger);
}

async function checkCallUsage(app: App, language: typeof languages[number]) {
  await openCallDetails(app, language, "call-status-one");
  visible(app, `text:${language.recordedTotal}`);
  const total = language.locale === "pt-BR" ? "1.360" : "1,360";
  const input = language.locale === "pt-BR" ? "1.280" : "1,280";
  expect(app.accessibility("call-total-tokens")?.name).toBe(total);
  await app.press("call-tab-usage");
  await app.waitFor("id:call-usage");
  expect(app.accessibility("call-tab-usage")).toMatchObject({ name: language.usage, selected: true });
  visible(app, "call-usage");
  visible(app, `text:${language.recordedTotal}`);
  for (const [field, value] of [
    ["total", total], ["reported-total", total], ["reported-input", input], ["output", "80"],
    ["cache-read", "—"], ["cache-write", "—"], ["hit-rate", "—"],
  ]) {
    const selector = `call-usage-${field}`;
    visible(app, selector);
    expect(app.accessibility(selector)?.name).toBe(value);
  }
}

async function checkAttemptLimit(app: App, language: typeof languages[number], name?: string) {
  const reads = app.storage()["fixture.limitsReads"];
  visible(app, "attempt-2-details");
  expect(app.accessibility("attempt-2-details")?.expanded).toBe(false);
  expect(app.shows("id:attempt-2-output-limit")).toBe(false);
  await app.press("attempt-2-details");
  await app.waitUntil(() => app.layout("attempt-2-reason") !== null);
  expect(app.accessibility("attempt-2-details")?.expanded).toBe(true);
  const list = visible(app, "call-attempts-list");
  const last = app.layout("attempt-2-reason")!;
  const overflow = Math.ceil(last.y + last.height - list.y - list.height);
  if (overflow > 0) await app.scroll("call-attempts-list", overflow);
  for (const field of ["details", "requested", "reported", "protocol", "first-byte", "first-text", "reason"]) visible(app, `attempt-2-${field}`);
  const label = visible(app, `text:${language.outputLimit}`);
  const value = visible(app, "attempt-2-output-limit");
  expect(label.x + label.width).toBeLessThanOrEqual(value.x);
  expect(app.accessibility("attempt-2-output-limit")).toMatchObject({
    name: language.locale === "pt-BR" ? "8.192" : "8,192", description: language.outputLimit,
  });
  expect(app.shows("id:attempt-2-output")).toBe(false);
  expect(app.storage()["fixture.limitsReads"]).toBe(reads);
  if (name) await capture(app, name);
  await app.press("attempt-2-details");
  await app.waitFor("id:attempt-2-output-limit", { state: "gone" });
  expect(app.accessibility("attempt-2-details")?.expanded).toBe(false);
}

async function checkAttemptTimeline(app: App, language: typeof languages[number], screenshot?: string) {
  await app.press("call-tab-attempts");
  await app.waitFor("id:call-attempts-list");
  const button = app.layout("attempt-2-details")!;
  if (button.clipped) {
    checkScrollbar(app, language.locale, language.attempts, "call-attempts-list");
    const list = visible(app, "call-attempts-list");
    const attempt = app.layout("call-attempt-2")!;
    const overflow = Math.ceil(attempt.y + attempt.height - list.y - list.height);
    expect(overflow).toBeGreaterThan(0);
    await app.scroll("call-attempts-list", overflow);
  }
  await checkAttemptLimit(app, language, screenshot);
  const list = visible(app, "call-attempts-list");
  const target = visible(app, "attempt-2-timeline");
  expect(target.y).toBeGreaterThanOrEqual(list.y);
  expect(target.y + target.height).toBeLessThanOrEqual(list.y + list.height);
  expect(app.accessibility("attempt-2-timeline")?.name).toContain(language.timeline);
  expect(app.accessibility("attempt-2-timeline")?.expanded).toBe(false);
  await app.press("attempt-2-timeline");
  await app.waitFor("id:attempt-2-created");
  expect(app.accessibility("attempt-2-timeline")?.expanded).toBe(true);
  const expanded = visible(app, "call-attempts-list");
  const last = app.layout("attempt-2-finished")!;
  const overflow = Math.ceil(last.y + last.height - expanded.y - expanded.height);
  if (overflow > 0) await app.scroll("call-attempts-list", overflow);
  for (const event of ["created", "sent", "response", "first-event-at", "first-text-at", "finished"]) {
    const selector = `attempt-2-${event}`;
    visible(app, selector);
    expect(app.accessibility(selector)?.name).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3}$/);
  }
  await app.press("attempt-2-timeline");
  await app.waitFor("id:attempt-2-first-event-at", { state: "gone" });
  expect(app.accessibility("attempt-2-timeline")?.expanded).toBe(false);
  visible(app, "call-attempts-list");
  await closeCallDetails(app, "call-status-one");
  await app.waitFor("id:call-attempts-list", { state: "gone" });
  expect(app.value("calls-search")).toBe("thread-a");
  expect(app.storage()["fixture.exportQuery"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
  expect(app.openedUrls()).toEqual([]);
  expect(app.dialogs()).toEqual([]);
}

test("AppKit timeline zh-CN repeated open and close at 820×558", async () => {
  const language = languages[0];
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: language.locale, colorScheme: "dark", network: {},
    storage: { "settings.language": language.locale, "settings.theme": "dark" },
  });
  await app.waitFor("overview-metrics");
  await checkCallSearch(app, language);
  const reads = app.storage()["fixture.callReads"];
  const expected: string[] = [];
  for (let round = 0; round < 10; round++) {
    await checkCallUsage(app, language);
    expect(JSON.parse(app.storage()["fixture.attemptReads"] ?? "[]")).toEqual(expected);
    await checkAttemptTimeline(app, language);
    expected.push("one");
    expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(expected);
    expect(app.storage()["fixture.callReads"]).toBe(reads);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
}, 120_000);

for (const theme of ["light", "dark"] as const) for (const language of languages) {
  const { locale, titles } = language;
  const suffix = theme === "dark" ? "-dark" : "";

  test(`AppKit ${theme} ${locale} saved call rates without current prices or attempts at 820×558`, async () => {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, colorScheme: theme, network: {},
      storage: {
        "settings.language": locale, "settings.theme": theme, "fixture.noGlobalPrices": "yes",
        "fixture.calls": JSON.stringify([{
          id: "archived", conversationId: "archived-session", route: "cursor_inference",
          inputTokens: 1280, freshInputTokens: 1280, outputTokens: 80, totalTokens: 1360, estimatedCostUsd: 0.0006,
          inputPerMillion: 0, outputPerMillion: 7.5, cacheReadPerMillion: 0.25, cacheWritePerMillion: 1.75,
        }]),
      },
    });
    await app.waitFor("overview-metrics");
    await app.press("nav-calls");
    await app.waitFor("id:call-status-archived");
    await openCallDetails(app, language, "call-status-archived");
    await app.press("call-tab-usage");
    await app.waitFor("id:call-usage");
    const viewport = visible(app, "call-usage");
    const hint = app.layout("call-usage-cost-hint")!;
    const overflow = Math.ceil(hint.y + hint.height - viewport.y - viewport.height);
    if (overflow > 0) await app.scroll("call-usage", overflow);
    for (const [field, value] of [
      ["rates", `${language.callRates} · ${language.priceUnit}`], ["input-price", "0"], ["output-price", "7.5"],
      ["cacheRead-price", "0.25"], ["cacheWrite-price", "1.75"], ["cost", "$0.0006"], ["cost-hint", language.callPrice],
    ]) {
      const selector = `call-usage-${field}`;
      visible(app, selector);
      expect(app.accessibility(selector)?.name).toBe(value);
    }
    await closeCallDetails(app, "call-status-archived");
    await app.waitFor("id:call-usage", { state: "gone" });
    const storage = app.storage();
    for (const key of ["priceReads", "globalPriceReads", "attemptReads", "tests"]) {
      expect(storage[`fixture.${key}`]).toBeUndefined();
    }
    expect(app.requests()).toEqual([]);
  }, 30_000);

  test(`AppKit ${theme} ${locale} four pages at 820×558`, async () => {
    const app = await open("./src/fixtures/Desktop.tsx", {
      platform: "macos", width: 820, height: 558, locale, colorScheme: theme, network: {},
      storage: {
        "fixture.attempts.test-1": JSON.stringify([{
          id: "attempt-1", number: 1, modelId: "alpha-1", protocol: "openai-chat", destination: "north.invalid",
          status: "completed", sendState: "response_received", httpStatus: 200,
        }]),
      },
    });
    await app.waitFor("overview-metrics");
    expect(app.storage()["fixture.starts"]).toBe("1");
    expect(app.windowIds()).toEqual(["main"]);
    const window = app.window("main");
    await app.press("nav-settings");
    await app.press(`settings-language-${locale}`);
    await app.waitUntil(() => app.storage()["settings.language"] === locale);
    await app.press(`settings-theme-${theme}`);
    await app.waitUntil(() => app.storage()["settings.theme"] === theme);
    expect(app.accessibility(`settings-theme-${theme}`)?.checked).toBe("true");
    const chrome = theme === "dark" ? "#0c0d0fff" : "#fafafaff";
    for (const [index, [page, ...selectors]] of pages.entries()) {
      const tab = `nav-${page}`;
      await app.press(tab);
      await app.waitFor(selectors.at(-1)!);
      expect(window.state()).toMatchObject({
        visible: true, minimized: false, contentBounds: { size: { width: 820, height: 558 } },
      });
      expect(app.count("role:tab")).toBe(4);
      expect(app.accessibility(tab)).toMatchObject({ name: titles[index], selected: true });
      expect(app.layout("desktop-header")).toMatchObject({ height: 44, width: 820 });
      expect(app.layout("desktop-status")).toMatchObject({ height: 34, width: 820 });
      expect(app.viewStyle("desktop-header")?.backgroundColor).toBe(chrome);
      expect(app.viewStyle("desktop-status")?.backgroundColor).toBe(chrome);
      for (const selector of [tab, ...selectors]) visible(app, selector);
      const help = visible(app, "status-help");
      const appearance = visible(app, "status-theme");
      const status = visible(app, "desktop-status");
      expect(help.x >= status.x && help.x + help.width <= status.x + status.width).toBe(true);
      expect(help.y >= status.y && help.y + help.height <= status.y + status.height).toBe(true);
      expect(help.x + help.width <= appearance.x || appearance.x + appearance.width <= help.x).toBe(true);
      expect(app.accessibility("status-help")).toMatchObject({ role: "button", name: language.guide, disabled: false });
      await capture(app, `${locale}-${page}${suffix}`);
      if (page === "overview") await checkOverviewMetrics(app);
      if (page === "calls") await checkGuide(app, language, suffix);
      if (page === "models") await checkModelLimits(app, language, `${locale}-model-limits${suffix}`);
      if (page === "settings") await checkSettings(app, language, `${locale}-global-pricing${suffix}`);
    }
    expect(app.requests()).toEqual([]);
    await checkModelTest(app, language, `${locale}-model-test${suffix}`);
    await checkCallSearch(app, language);
    await checkCallUsage(app, language);
    expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["test-1"]);
    await checkAttemptTimeline(app, language, `${locale}-attempt-limit${suffix}`);
    expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["test-1", "one"]);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }, 60_000);
}
