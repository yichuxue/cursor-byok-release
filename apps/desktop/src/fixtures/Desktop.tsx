import type { CallAttempt, CallExportDialog, CallExportResult, CallPage, CallQuery, CallRow, CallScope, ChannelDraft, ChannelRow, CommitDraft, CursorProxyState, DiagnosticDialog, DiagnosticResult, ExternalApiState, ModelLimits, ModelPricing, ModelPricingSnapshot, ModelTestMetrics, Snapshot, StoragePreview, StoragePreviewQuery, Usage } from "cursor-byok/native";
import { fontScale, host, OffscreenCanvas, Storage } from "nsh";
import { trimCallSearch } from "../screens/CallFormat";
import { startDesktop } from "../shell/Application";

let channels: Omit<ChannelRow, "revision" | "hasEnabledGrant">[] = [
  { id: "north", name: "North", protocol: "openai-chat", baseUrl: "https://north.invalid", useFullUrl: false, models: [{ id: "alpha", model: "alpha-1", selected: true }], defaultModel: "alpha-1" },
  { id: "south", name: "South", protocol: "anthropic", baseUrl: "https://south.invalid", useFullUrl: false, models: [{ id: "beta", model: "beta-2", selected: true }], defaultModel: "" },
];
type FixtureModel = Omit<Snapshot["models"][number], "origin" | "testVersion" | "supportsAgent">;
let models: FixtureModel[] = [
  { id: "alpha", channelId: "north", name: "Alpha", model: "alpha-1", protocol: "openai-chat", isDefault: true },
  { id: "beta", channelId: "south", name: "Beta", model: "beta-2", protocol: "anthropic", isDefault: false },
];
const discoveries: string[] = [];
let testChange = "";
const tests: string[] = [];
const testKinds: string[] = [];
const channelWrites: string[] = [];
const channelRevisions = new Map<string, number>();
const channelKeys = new Set<string>(["north", "south"]);
const orderWrites: { previous: string[]; ordered: string[] }[] = [];
const batchWrites: { ids: string[]; enabled: boolean }[] = [];
let defaultClears = 0;
const modelPrices = new Map<string, ModelPricing>();
const priceReads: string[] = [];
const priceWrites: string[] = [];
const savedLimits = new Map<string, ModelLimits>();
const limitsReads: { id: string; version: string }[] = [];
const limitsWrites: { id: string; version: string }[] = [];
let globalPrices: ModelPricing | undefined;
let globalPriceReads = 0;
let globalPriceWrites = 0;
let recordingReads = 0;
let recordingWrites = 0;
let commitDraft: CommitDraft = { modelId: "", prompt: "", locale: "en-US", diffLimit: 40000 };
let commitReads = 0;
let commitWrites = 0;
const attemptReads: string[] = [];
let attemptsFailed = false;
let testInProgress = false;
let stopTest: (() => void) | undefined;
let stopExport: (() => void) | undefined;
let exportFailed = false;
let cancelExportFailed = false;
let stopDiagnostics: (() => void) | undefined;
let diagnosticsFailed = false;
let cancelDiagnosticsFailed = false;
let backupReads = 0;
let stopStorage: (() => void) | undefined;
let storageFailed = false;
let cancelStorageFailed = false;
let previewNumber = 0;
let pendingCleanup: { id: string; scope: string; preview: number } | undefined;
let summariesCleared = false;
const cleanupRequests: number[] = [];
type FixtureCall = CallRow & { modelId?: string };
let aggregateSamples = false;
let lastTest: FixtureCall | undefined;
const windowCalls: FixtureCall[] = [];
const recent = Date.now() - 60_000;
const history: FixtureCall[] = [
  {
    id: "one", conversationId: "thread-a", model: "alpha-1", route: "cursor_inference", status: "completed", sendState: "response_received",
    destination: "north.invalid:8443", protocol: "openai-chat", responseModelId: "alpha-1-2026-12-15", ttftMs: 0, httpStatus: 200,
    selectionReason: "run_binding", reasoningEffort: "high", fast: true,
    modelId: "alpha", createdMs: recent, durationMs: 1200, inputTokens: 1280, outputTokens: 80, totalTokens: 1360, estimatedCostUsd: 0.18,
  },
  {
    id: "two", conversationId: "thread-b", model: "beta-2", route: "external_api", status: "error", sendState: "failed_before_send",
    destination: "south.invalid", protocol: "anthropic", selectionReason: "public_name", reasoningEffort: "none", fast: false,
    modelId: "retired-beta", createdMs: recent - 10_000, durationMs: 50, inputTokens: -1, outputTokens: -1, estimatedCostUsd: -1,
  },
  {
    id: "three", conversationId: "", model: "local-3", route: "local_byok", status: "running", sendState: "send_started",
    protocol: "openai-responses", selectionReason: null, reasoningEffort: null, fast: null,
    createdMs: recent - 20_000, durationMs: -1, inputTokens: -1, outputTokens: -1, estimatedCostUsd: -1,
  },
];
const defaultCaCommand = 'sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain "/Users/fixture/cursor-byok-ca.crt"';
const initialCursor = {
  cursorEnabled: false,
  editorInferenceObserved: false,
  editorUnsupportedMode: false,
};
let cursor = { ...initialCursor };
let caState = "ready";
let caInstallCommand: string | null = null;
let proxySettingsApplied = true;
let proxyUrl = "http://127.0.0.1:49152";
let caInits = 0;
const cursorWrites: boolean[] = [];
let cursorAppState = "unknown";
const defaultExternalApi: ExternalApiState = {
  enabled: false,
  running: false,
  stopping: false,
  configuredPort: 0,
  listeningPort: null,
  hasApiKey: false,
  error: null,
};
let externalApi: ExternalApiState = { ...defaultExternalApi };
let externalGeneration = 0;
const externalConfigs: { enabled: boolean; port: number; hasKey: boolean }[] = [];
const listeners = new Set<{ listener: () => void; cursorState: (state: string) => void }>();
let live = false;
let unknownUsage = false;
let pricing = "";
let startupFailed = false;
let starts = 0;
let started = false;
let logFailed = false;
let reads = 0;
let overviewReads = 0;
const overviewCancels: string[] = [];
const pendingOverview = new Map<string, () => void>();
let callReads = 0;
const notify = () => listeners.forEach(subscription => subscription.listener());

async function currentGlobalPrices(): Promise<ModelPricing> {
  if (globalPrices) return globalPrices;
  if (await Storage.getItem("fixture.noGlobalPrices") || await Storage.getItem("fixture.globalPriceMissing")) {
    return { mode: "unknown", inputPerMillion: "", outputPerMillion: "", cacheReadPerMillion: "", cacheWritePerMillion: "" };
  }
  return { mode: "custom", inputPerMillion: "3", outputPerMillion: "15", cacheReadPerMillion: "0.3", cacheWritePerMillion: "3.75" };
}

async function failOnce(operation: string) {
  const key = `fixture.${operation}Error`;
  const reason = await Storage.getItem(key);
  if (!reason) return;
  await Storage.removeItem(key);
  throw new Error(reason);
}

function selectedCalls(scope?: CallScope | null) {
  const rows = [...(lastTest ? [lastTest] : []), ...windowCalls, ...history];
  if (!scope) return rows;
  const { startMs, endMs, modelIds } = scope;
  const matchesModel = (call: FixtureCall) => !modelIds.length || (call.modelId != null && modelIds.includes(call.modelId));
  if (startMs == null && endMs == null && modelIds.length) return rows.filter(matchesModel);
  if (startMs == null || endMs == null || startMs < 0 || endMs <= startMs || endMs - startMs > 365 * 86_400_000) {
    throw new Error("invalid call range");
  }
  return rows.filter(call => startMs <= call.createdMs && call.createdMs < endMs && matchesModel(call));
}

function prepareMetricSamples(partial: boolean) {
  aggregateSamples = true;
  const alpha = { ...history[0], inputTokens: -1, outputTokens: -1, totalTokens: null, estimatedCostUsd: -1 };
  const beta = { ...history[1], modelId: "beta", status: "completed", sendState: "response_received", totalTokens: null };
  const rows: FixtureCall[] = partial ? [
    { ...alpha, id: "read-only", cacheReadTokens: 2 },
    { ...alpha, id: "write-only", cacheWriteTokens: 3 },
    { ...alpha, id: "cache-only", cacheReadTokens: 4, cacheWriteTokens: 5 },
    { ...alpha, id: "output-only", outputTokens: 6 },
    { ...beta, id: "anthropic", inputTokens: 7, cacheReadTokens: 3, cacheWriteTokens: 1, outputTokens: 2, estimatedCostUsd: 0.01 },
    { ...alpha, id: "overdrawn", inputTokens: 3, cacheReadTokens: 4 },
    { ...alpha, id: "input-only", inputTokens: 8 },
  ] : [
    { ...alpha, id: "known", inputTokens: 80, cacheReadTokens: 16, cacheWriteTokens: 0, outputTokens: 20, totalTokens: 100, estimatedCostUsd: 0.12 },
    { ...beta, id: "zero", inputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, outputTokens: 0, totalTokens: 0, estimatedCostUsd: 0 },
    { ...history[1], id: "missing", modelId: "beta" },
    { ...alpha, id: "unpriced", inputTokens: 20, cacheReadTokens: 4, cacheWriteTokens: 0, outputTokens: 5, totalTokens: 25 },
    ...Array.from({ length: 20 }, (_, index) => ({ ...alpha, id: `total-${index + 1}`, totalTokens: 10 })),
  ];
  for (const [index, row] of rows.entries()) {
    row.createdMs = recent - index * 1000;
    const fresh = row.protocol === "anthropic" ? row.inputTokens : row.inputTokens - (row.cacheReadTokens ?? 0) - (row.cacheWriteTokens ?? 0);
    row.freshInputTokens = fresh >= 0 ? fresh : null;
    if (row.inputTokens >= 0 && fresh < 0) row.cacheReadTokens = row.cacheWriteTokens = null;
  }
  history.splice(0, history.length, ...rows);
}

function matchesMetric(call: CallRow, metric: CallQuery["metric"]): boolean {
  if (metric == null) return true;
  if (call.route === "cursor_official") return metric.endsWith("_missing");
  switch (metric) {
    case "tokens": return (call.totalTokens ?? -1) >= 0 || call.outputTokens >= 0 || call.freshInputTokens != null ||
      (call.inputTokens < 0 && (call.cacheReadTokens != null || call.cacheWriteTokens != null));
    case "cache_hit": return call.freshInputTokens != null && call.cacheReadTokens != null;
    case "cost": return call.estimatedCostUsd >= 0;
    case "tokens_missing": return !matchesMetric(call, "tokens");
    case "cache_hit_missing": return !matchesMetric(call, "cache_hit");
    case "cost_missing": return !matchesMetric(call, "cost");
    default: throw new Error("invalid call metric");
  }
}

function sampleUsage(rows: CallRow[]) {
  const measured = rows.filter(row => matchesMetric(row, "tokens"));
  const hits = rows.filter(row => matchesMetric(row, "cache_hit"));
  const priced = rows.filter(row => matchesMetric(row, "cost"));
  const partial = rows.filter(row => row.freshInputTokens == null || row.outputTokens < 0);
  const hitReads = hits.reduce((sum, row) => sum + row.cacheReadTokens!, 0);
  const prompt = hits.reduce((sum, row) => sum + row.freshInputTokens!, hitReads);
  const output = rows.filter(row => row.outputTokens >= 0);
  return {
    measuredCalls: measured.length, unknownTotalCalls: partial.filter(row => row.totalTokens == null).length,
    totalTokens: measured.reduce((sum, row) => sum + (row.totalTokens ?? ((row.freshInputTokens ?? 0) + (row.cacheReadTokens ?? 0)
      + (row.cacheWriteTokens ?? 0) + Math.max(0, row.outputTokens))), 0),
    unknownUsageCalls: partial.length,
    inputCalls: rows.filter(row => row.freshInputTokens != null).length,
    inputTokens: rows.reduce((sum, row) => sum + (row.freshInputTokens ?? 0), 0),
    outputCalls: output.length, outputTokens: output.reduce((sum, row) => sum + row.outputTokens, 0),
    cachedTokens: rows.reduce((sum, row) => sum + (row.cacheReadTokens ?? 0), 0),
    cacheWriteTokens: rows.reduce((sum, row) => sum + (row.cacheWriteTokens ?? 0), 0),
    cacheReadCalls: rows.filter(row => row.cacheReadTokens != null).length,
    cacheWriteCalls: rows.filter(row => row.cacheWriteTokens != null).length, cacheHitCalls: hits.length,
    cacheHitRate: prompt ? hitReads / prompt : null,
    unknownCostCalls: rows.length - priced.length, cost: priced.reduce((sum, row) => sum + row.estimatedCostUsd, 0),
    cacheCost: 0, savedCost: 0,
  };
}

function matchingCalls(query: CallQuery) {
  const trimmed = trimCallSearch(query.search);
  if (query.searchMode != null && (!trimmed || query.routes.length ||
      !["call_id", "session_id"].includes(query.searchMode))) throw new Error("invalid call search");
  return selectedCalls(query.scope).filter(call => {
    if (!matchesMetric(call, query.metric)) return false;
    if (query.status !== "all" && query.status !== call.status) return false;
    const source = call.route === "cursor_agents_window" ? "cursor_inference" : call.route;
    if (query.source && query.source !== source) return false;
    if (query.searchMode === "call_id") return call.id === query.search;
    if (query.searchMode === "session_id") {
      return call.conversationId === query.search && call.route !== "model_test" && call.conversationId !== call.id &&
        (call.route !== "cursor_official" || call.id !== `cursor:${call.conversationId}`);
    }
    return !trimmed || query.routes.includes(call.route) || [call.model, call.id, call.conversationId].some(
      value => value.toLowerCase().includes(trimmed),
    );
  });
}

async function attemptsFor(id: string): Promise<CallAttempt[]> {
  const attempts = await Storage.getItem(`fixture.attempts.${id}`);
  if (attempts) return JSON.parse(attempts);
  if (id === "one") return [
    { id: "one-1", number: 1, status: "error", sendState: "failed_before_send", destination: "unavailable.invalid", durationMs: 0,
      createdAtMs: recent + 10, firstEventAtMs: null, firstTextAtMs: null, finishedAtMs: recent + 10, modelId: "alpha-1", protocol: "openai-chat" },
    { id: "one-2", number: 2, status: "completed", sendState: "response_received", destination: "north.invalid:8443", maxOutputTokens: 8192,
      modelId: "alpha-1", protocol: "openai-chat", responseModelId: "alpha-1-2026-12-15", ttfbMs: 10, ttftMs: 40, finishReason: "stop",
      createdAtMs: recent + 20, startedAtMs: recent + 20, responseAtMs: recent + 30, firstEventAtMs: recent + 40,
      firstTextAtMs: recent + 60, finishedAtMs: recent + 1200, durationMs: 1180, httpStatus: 200 },
  ];
  if (id === "three") return [
    { id: "three-1", number: 1, status: "running", sendState: "send_started", createdAtMs: recent - 20_000, startedAtMs: recent - 20_000,
      modelId: "local-3", protocol: "openai-responses" },
  ];
  return [];
}

function backgroundCall() {
  cursor.cursorEnabled = true;
  setTimeout(() => {
    windowCalls.push({
      id: "background", conversationId: "thread-a", model: "background-model", route: "cursor_editor", status: "running", sendState: "send_started",
      protocol: "openai-chat",
      createdMs: Date.now() - 1, durationMs: -1, inputTokens: -1, outputTokens: -1, estimatedCostUsd: -1,
    });
    notify();
  }, 500);
  setTimeout(() => {
    windowCalls[0] = { ...windowCalls[0], status: "completed", sendState: "response_received", durationMs: 400, inputTokens: 32, outputTokens: 8, estimatedCostUsd: 0.00036 };
    notify();
    cursor.editorInferenceObserved = true;
    notify();
  }, 900);
}

function enabledModels() {
  return models.filter(row => !row.channelId || channels.some(channel => channel.id === row.channelId && channel.models.some(item => item.id === row.id && item.selected)));
}

function channelRevision(id: string) {
  return `${id}:${channelRevisions.get(id) ?? 0}`;
}

function advanceRevision(id: string) {
  channelRevisions.set(id, (channelRevisions.get(id) ?? 0) + 1);
}

function applySelection(ids: string[], enabled: boolean) {
  channels = channels.map(channel => {
    if (!channel.models.some(row => ids.includes(row.id) && row.selected !== enabled)) return channel;
    advanceRevision(channel.id);
    return { ...channel, models: channel.models.map(row => ids.includes(row.id) ? { ...row, selected: enabled } : row) };
  });
}

host.on("changeChannel", ({ id, silent }: { id: string; silent?: boolean }) => {
  advanceRevision(id);
  if (!silent) notify();
});

host.on("setChannelKey", ({ id, hasKey }: { id: string; hasKey: boolean }) => {
  if (hasKey) channelKeys.add(id);
  else channelKeys.delete(id);
  advanceRevision(id);
  notify();
});

host.on("notifyChange", notify);

host.on("cursorAppChanged", (state: string) => {
  cursorAppState = state;
  listeners.forEach(subscription => subscription.cursorState(state));
});

host.on("setCaState", ({ state, command, silent }: { state: string; command?: string | null; silent?: boolean }) => {
  caState = state;
  caInstallCommand = command !== undefined ? command : state === "untrusted" ? defaultCaCommand : null;
  if (!silent) notify();
});

host.on("replaceExternalApi", ({ silent, ...update }: Partial<ExternalApiState> & { port?: number; silent?: boolean }) => {
  externalGeneration++;
  const port = update.port;
  if (port !== undefined) {
    externalApi = {
      enabled: true,
      running: true,
      stopping: false,
      configuredPort: port,
      listeningPort: port,
      hasApiKey: true,
      error: null,
    };
  } else {
    externalApi = { ...externalApi, ...update };
  }
  if (!silent) notify();
});

host.on("testInProgress", (busy: boolean) => { testInProgress = busy; });

host.on("measureSearchHint", ({ mode, text }: { mode: string; text: string }) => {
  const context = new OffscreenCanvas(1, 1).getContext("2d");
  context.font = `${13 * fontScale()}px system-ui`;
  void Storage.setItem(`fixture.searchWidth.${mode}`, String(context.measureText(text).width));
});

function validateDraft(draft: ChannelDraft, action: "discovery" | "save") {
  const current = channels.find(channel => channel.id === draft.id);
  if (draft.id ? !current || draft.revision !== channelRevision(draft.id) : draft.revision !== "") {
    throw new Error(`channel ${action} failed`);
  }
  const sameScope = !!current && current.baseUrl === draft.baseUrl && current.protocol === draft.protocol && current.useFullUrl === draft.useFullUrl;
  if (!sameScope && !draft.apiKey.trim()) throw new Error("credentials unavailable");
  return sameScope && channelKeys.has(current.id);
}

function testTarget(row: FixtureModel) {
  const channel = channels.find(channel => channel.id === row.channelId);
  const changed = row.id === "alpha" ? testChange : "";
  const origin = changed === "unknown" ? "" : new URL(channel?.baseUrl ?? "https://unassigned.invalid").origin;
  const revision = channelRevisions.get(row.channelId) ?? 0;
  return { ...row, origin, supportsAgent: row.protocol !== "gemini", testVersion: `${row.id}:${row.protocol}:${origin}:${revision}` };
}

function limitsTarget(id: string, version: string) {
  const row = enabledModels().find(model => model.id === id);
  if (!row?.channelId || testTarget(row).testVersion !== version) throw new Error("model limits changed");
  return row;
}

function limitTokens(text: string) {
  if (text === "") return "";
  if (!/^[0-9]+$/.test(text) || Number(text) < 1 || Number(text) > 2147483647) throw new Error("model limits conflict");
  return String(Number(text));
}

function currentCursorProxy(): CursorProxyState {
  const active = cursor.cursorEnabled && caState === "ready";
  return {
    caState,
    settingsApplied: active && proxySettingsApplied,
    proxyUrl: active ? proxyUrl : null,
    caInstallCommand: caState === "ready" ? null : caInstallCommand,
  };
}

const gateway = {
  async start() {
    await Storage.setItem("fixture.starts", String(++starts));
    if (await Storage.getItem("fixture.slowStart")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("start");
    if (startupFailed) {
      startupFailed = false;
      throw new Error("internal database details");
    }
    started = true;
  },
  onChange(listener: () => void, cursorState: (state: string) => void) {
    const subscription = { listener, cursorState };
    listeners.add(subscription);
    cursorState(cursorAppState);
    void Storage.setItem("fixture.listeners", String(listeners.size));
    return () => {
      listeners.delete(subscription);
      void Storage.setItem("fixture.listeners", String(listeners.size));
    };
  },
  async snapshot(): Promise<Snapshot> {
    void Storage.setItem("fixture.reads", String(++reads));
    if (!started) throw new Error("snapshot before startup");
    if (reads === 1 && await Storage.getItem("fixture.snapshotFailure")) throw new Error("internal snapshot details");
    const data: Snapshot = {
      ...cursor,
      cursorProxy: currentCursorProxy(),
      externalApi: { ...externalApi },
      channels: channels.map(channel => ({
        ...channel,
        revision: channelRevision(channel.id),
        hasEnabledGrant: channelKeys.has(channel.id),
        defaultModel: models.find(row => row.channelId === channel.id && row.isDefault)?.model ?? "",
      })),
      models: enabledModels().map(testTarget),
      callCount: history.length ? (summariesCleared ? 1231 : 1234) : windowCalls.length + Number(!!lastTest),
      traceCount: history.length ? (summariesCleared ? 45 : 47) : 0,
    };
    if ((live && reads === 2) || Number(await Storage.getItem("fixture.slowSnapshot")) === reads) {
      await new Promise<void>(resolve => setTimeout(resolve, 600));
    }
    return data;
  },
  async initializeCa() {
    await Storage.setItem("fixture.caInits", String(++caInits));
    if (await Storage.getItem("fixture.slowCaInit")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("caInit");
    caState = await Storage.getItem("fixture.caAfterInit") ?? "untrusted";
    caInstallCommand = caState === "ready" ? null : (await Storage.getItem("fixture.caInstallCommand") ?? defaultCaCommand);
    notify();
  },
  async callPage(query: CallQuery): Promise<CallPage> {
    if (logFailed) {
      logFailed = false;
      throw new Error("fixture log failure");
    }
    const matches = matchingCalls(query);
    const page = Math.min(query.page, Math.max(1, Math.ceil(matches.length / query.pageSize)));
    const start = (page - 1) * query.pageSize;
    await Storage.setItem("fixture.callReads", String(++callReads));
    await Storage.setItem("fixture.callQuery", JSON.stringify(query));
    if (query.page === 2 && await Storage.getItem("fixture.slowPage")) {
      await new Promise<void>(resolve => setTimeout(resolve, 500));
    }
    return { page, total: matches.length, calls: matches.slice(start, start + query.pageSize) };
  },
  async exportCalls(query: CallQuery, dialog: CallExportDialog): Promise<CallExportResult> {
    await Storage.setItem("fixture.exportQuery", JSON.stringify(query));
    await Storage.setItem("fixture.exportDialog", JSON.stringify(dialog));
    if (!exportFailed && await Storage.getItem("fixture.exportFailure")) {
      exportFailed = true;
      throw new Error("PRIVATE_EXPORT_ERROR");
    }
    let cancelled = !!await Storage.getItem("fixture.exportDialogCancel");
    const matches = matchingCalls(query);
    if (await Storage.getItem("fixture.slowExport")) {
      cancelled = await new Promise<boolean>(resolve => {
        const timer = setTimeout(() => resolve(false), 1500);
        stopExport = () => { clearTimeout(timer); resolve(true); };
      });
    }
    stopExport = undefined;
    if (await Storage.getItem("fixture.exportFailureAfterCancel")) throw new Error("PRIVATE_EXPORT_ERROR");
    if (cancelled) return { cancelled, totalCalls: 0, exportedCalls: 0, exportedAttempts: 0, omittedAttempts: 0,
      truncated: false, truncationReasons: [], fileName: "" };
    const reasons = await Storage.getItem("fixture.exportReasons");
    const truncationReasons: string[] = reasons ? JSON.parse(reasons) : await Storage.getItem("fixture.exportTruncated") ? ["calls", "attempts_per_call"] : [];
    const exported = truncationReasons.includes("record_bytes") ? [] :
      truncationReasons.some(reason => reason !== "attempts_per_call") ? matches.slice(0, 2) : matches;
    const attempts = await Promise.all(exported.map(call => call.route === "cursor_official" ? [] : attemptsFor(call.id)));
    const exportedAttempts = attempts.reduce((sum, rows) => sum + rows.length, 0);
    const omittedAttempts = exported.length && truncationReasons.includes("attempts_per_call") ? 3 : 0;
    await Storage.setItem("fixture.exportIds", JSON.stringify(exported.map(call => call.id)));
    return { cancelled, totalCalls: matches.length, exportedCalls: exported.length, exportedAttempts, omittedAttempts,
      truncated: truncationReasons.length > 0, truncationReasons, fileName: "cursor-byok-calls.json" };
  },
  async cancelExport() {
    if (!cancelExportFailed && await Storage.getItem("fixture.delayedCancelFailure")) {
      cancelExportFailed = true;
      stopExport?.();
      await new Promise<void>(resolve => setTimeout(resolve, 800));
      throw new Error("PRIVATE_CANCEL_ERROR");
    }
    if (!cancelExportFailed && await Storage.getItem("fixture.cancelExportFailure")) {
      cancelExportFailed = true;
      throw new Error("PRIVATE_CANCEL_ERROR");
    }
    await Storage.setItem("fixture.cancelExport", "done");
    stopExport?.();
  },
  async saveDiagnostics(dialog: DiagnosticDialog): Promise<DiagnosticResult> {
    await Storage.setItem("fixture.diagnosticDialog", JSON.stringify(dialog));
    if (!diagnosticsFailed && await Storage.getItem("fixture.diagnosticFailure")) {
      diagnosticsFailed = true;
      throw new Error("PRIVATE_DIAGNOSTIC_ERROR");
    }
    let cancelled = !!await Storage.getItem("fixture.diagnosticDialogCancel");
    if (await Storage.getItem("fixture.slowDiagnostics")) {
      cancelled = await new Promise<boolean>(resolve => {
        const timer = setTimeout(() => resolve(false), 1500);
        stopDiagnostics = () => { clearTimeout(timer); resolve(true); };
      });
    }
    stopDiagnostics = undefined;
    if (await Storage.getItem("fixture.diagnosticFailureAfterCancel")) throw new Error("PRIVATE_DIAGNOSTIC_ERROR");
    if (!cancelled) await Storage.setItem("fixture.diagnosticSaved", "done");
    return { cancelled, fileName: "cursor-byok-diagnostics.json" };
  },
  async cancelDiagnostics() {
    if (!cancelDiagnosticsFailed && await Storage.getItem("fixture.delayedDiagnosticCancelFailure")) {
      cancelDiagnosticsFailed = true;
      stopDiagnostics?.();
      await new Promise<void>(resolve => setTimeout(resolve, 800));
      throw new Error("PRIVATE_DIAGNOSTIC_CANCEL_ERROR");
    }
    if (!cancelDiagnosticsFailed && await Storage.getItem("fixture.cancelDiagnosticsFailure")) {
      cancelDiagnosticsFailed = true;
      throw new Error("PRIVATE_DIAGNOSTIC_CANCEL_ERROR");
    }
    await Storage.setItem("fixture.cancelDiagnostics", "done");
    stopDiagnostics?.();
  },
  async upgradeBackups() {
    const read = ++backupReads;
    await Storage.setItem("fixture.backupReads", String(read));
    if (Number(await Storage.getItem("fixture.slowBackupRead")) === read) {
      await new Promise<void>(resolve => setTimeout(resolve, 1000));
    }
    const result = await Storage.getItem(`fixture.backups.${read}`);
    if (result === "limit") throw new Error("upgrade backup limit exceeded");
    if (result === "failure") throw new Error("PRIVATE_BACKUP_PATH");
    return JSON.parse(result ?? "[]");
  },
  async detailedLogging() {
    const first = ++recordingReads === 1;
    await Storage.setItem("fixture.recordingReads", String(recordingReads));
    if (first && await Storage.getItem("fixture.recordingReadFailure")) throw new Error("PRIVATE_RECORDING_ERROR");
    return await Storage.getItem("fixture.detailedLogging") === "yes";
  },
  async disableDetailedLogging() {
    const first = ++recordingWrites === 1;
    await Storage.setItem("fixture.recordingWrites", String(recordingWrites));
    const delay = await Storage.getItem("fixture.slowRecording");
    if (delay === "hold") {
      await new Promise<void>(resolve => {
        const stop = host.on("releaseRecording", () => {
          stop();
          resolve();
        });
      });
    } else if (delay) {
      await new Promise<void>(resolve => setTimeout(resolve, 750));
    }
    if (first && await Storage.getItem("fixture.recordingWriteFailure")) throw new Error("PRIVATE_RECORDING_ERROR");
    await Storage.setItem("fixture.detailedLogging", "no");
  },
  async storagePreview(query: StoragePreviewQuery): Promise<StoragePreview | null> {
    pendingCleanup = undefined;
    previewNumber++;
    await Storage.setItem("fixture.storageQuery", JSON.stringify(query));
    if (!storageFailed && await Storage.getItem("fixture.storageFailure")) {
      storageFailed = true;
      throw new Error("PRIVATE_STORAGE_ERROR");
    }
    let cancelled = false;
    if (await Storage.getItem("fixture.slowStorage")) {
      cancelled = await new Promise<boolean>(resolve => {
        const timer = setTimeout(() => resolve(false), 1500);
        stopStorage = () => { clearTimeout(timer); resolve(true); };
      });
    }
    stopStorage = undefined;
    if (await Storage.getItem("fixture.storageFailureAfterCancel")) throw new Error("PRIVATE_STORAGE_ERROR");
    if (cancelled) return null;
    const mode = await Storage.getItem("fixture.cleanupPreview");
    const matching = query.beforeMs == null || (mode && mode !== "empty") ? 1 : 0;
    const active = query.beforeMs == null && !mode;
    const summaries = query.scope === "all" ? matching : 0;
    if (mode && mode !== "missing") pendingCleanup = { id: `cleanup-${previewNumber}`, scope: query.scope, preview: previewNumber };
    return {
      scope: query.scope, beforeMs: mode === "mismatch" ? (query.beforeMs ?? 0) + 1 : query.beforeMs,
      previewOnly: true, cleanupId: mode === "blank" ? "  " : pendingCleanup?.id,
      matchedCalls: 3 * matching, matchedTraces: 2 * matching,
      activeCalls: Number(active || mode === "active"), activeAttempts: Number(active || mode === "activeAttempt"),
      activeTraces: Number(active || mode === "activeTrace"),
      affected: { calls: 3 * summaries, attempts: 2 * summaries, requests: 2 * matching, responseChunks: 4 * matching,
        traces: 2 * summaries, artifacts: 3 * matching, blobs: matching },
      logicalContentBytes: mode === "zeroBytes" ? 0 : 8192 * matching, retainedSharedBlobs: matching,
    };
  },
  async cancelStoragePreview() {
    if (!cancelStorageFailed && await Storage.getItem("fixture.delayedStorageCancelFailure")) {
      cancelStorageFailed = true;
      stopStorage?.();
      await new Promise<void>(resolve => setTimeout(resolve, 800));
      throw new Error("PRIVATE_STORAGE_CANCEL_ERROR");
    }
    if (!cancelStorageFailed && await Storage.getItem("fixture.cancelStorageFailure")) {
      cancelStorageFailed = true;
      throw new Error("PRIVATE_STORAGE_CANCEL_ERROR");
    }
    await Storage.setItem("fixture.cancelStorage", "done");
    stopStorage?.();
  },
  async clearStatistics(cleanupId: string) {
    const pending = pendingCleanup;
    pendingCleanup = undefined;
    cleanupRequests.push(pending?.id === cleanupId ? pending.preview : -1);
    await Storage.setItem("fixture.cleanupRequests", JSON.stringify(cleanupRequests));
    const result = await Storage.getItem("fixture.cleanupResult");
    if (result === "slow") await new Promise<void>(resolve => setTimeout(resolve, 1000));
    if (result === "failed") throw new Error("PRIVATE_CLEANUP_ERROR");
    if (!pending || pending.id !== cleanupId || result === "stale") return false;
    if (pending.scope === "all") summariesCleared = true;
    notify();
    return true;
  },
  async callAttempts(id: string): Promise<CallAttempt[]> {
    attemptReads.push(id);
    await Storage.setItem("fixture.attemptReads", JSON.stringify(attemptReads));
    if (!attemptsFailed && await Storage.getItem("fixture.attemptsFailure")) {
      attemptsFailed = true;
      throw new Error("fixture attempts failure");
    }
    if (id === await Storage.getItem("fixture.slowAttempts")) {
      await new Promise<void>(resolve => setTimeout(resolve, 700));
    }
    return attemptsFor(id);
  },
  async overview(startMs: number, endMs: number, modelIds: string[], requestId: string): Promise<Usage> {
    void Storage.setItem("fixture.overviewReads", String(++overviewReads));
    const duration = endMs - startMs;
    const granularity = duration <= 3600000 ? "minute" : duration <= 216000000 ? "hour" : "day";
    const interval = { minute: 60000, hour: 3600000, day: 86400000 }[granularity];
    const first = Math.floor(startMs / interval);
    const samples = Math.ceil(endMs / interval) - first;
    const today = Math.floor(Date.now() / 86400000);
    const rows = selectedCalls({ startMs, endMs, modelIds });
    const statusCount = (status: string) => rows.filter(row => row.status === status).length;
    const requests = rows.length;
    const empty = unknownUsage || !requests || !history.length;
    const partial = pricing === "partial" || pricing === "partial-zero";
    const unknownCostCalls = unknownUsage || pricing === "missing" ? requests : partial && requests ? 2 : 0;
    const zeroCost = empty || pricing === "missing" || pricing === "partial-zero";
    const coverage = empty ? 0 : requests;
    const metrics = aggregateSamples ? sampleUsage(rows) : undefined;
    const usage: Partial<Usage> = metrics ?? JSON.parse(await Storage.getItem("fixture.usage") ?? "{}");
    const tokens = {
      inputTokens: usage.inputTokens ?? (empty ? 0 : 1216), outputTokens: usage.outputTokens ?? (empty ? 0 : 80),
      cachedTokens: usage.cachedTokens ?? (empty ? 0 : 64), cacheWriteTokens: usage.cacheWriteTokens ?? 0,
    };
    const unknownUsageCalls = usage.unknownUsageCalls ?? (empty ? requests : 0);
    const totals = {
      totalTokens: usage.totalTokens ?? tokens.inputTokens + tokens.cachedTokens + tokens.cacheWriteTokens + tokens.outputTokens,
      unknownTotalCalls: usage.unknownTotalCalls ?? unknownUsageCalls, measuredCalls: usage.measuredCalls ?? coverage,
    };
    const bucket = {
      requests, ...totals, ...tokens, unknownUsageCalls,
      inputCalls: usage.inputCalls ?? coverage, outputCalls: usage.outputCalls ?? coverage,
      cacheReadCalls: usage.cacheReadCalls ?? coverage, cacheWriteCalls: usage.cacheWriteCalls ?? coverage,
    };
    const inactive = {
      requests: 0, totalTokens: 0, unknownTotalCalls: 0, measuredCalls: 0, unknownUsageCalls: 0,
      inputTokens: 0, outputTokens: 0, cachedTokens: 0, cacheWriteTokens: 0,
      inputCalls: 0, outputCalls: 0, cacheReadCalls: 0, cacheWriteCalls: 0,
    };
    await Storage.setItem("fixture.overview", JSON.stringify({ startMs, endMs, modelIds, granularity, requestId }));
    if (await Storage.getItem("fixture.usageFailure")) throw new Error("fixture usage failure");
    if (granularity === "minute" && await Storage.getItem("fixture.slowUsage")) {
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(resolve, 500);
        pendingOverview.set(requestId, () => {
          clearTimeout(timer);
          reject(new Error("fixture overview cancelled"));
        });
      }).finally(() => { pendingOverview.delete(requestId); });
    }
    return {
      ...bucket, granularity,
      successful: statusCount("completed"), failed: statusCount("error"),
      cancelled: statusCount("cancelled"), interrupted: statusCount("interrupted"), running: statusCount("running"),
      unknownCostCalls: metrics?.unknownCostCalls ?? unknownCostCalls, cost: metrics?.cost ?? (zeroCost ? 0 : history[0].estimatedCostUsd),
      cacheCost: metrics?.cacheCost ?? (zeroCost ? 0 : pricing === "subcent" ? 0.000002 : 0.01),
      savedCost: metrics?.savedCost ?? (zeroCost ? 0 : pricing === "subcent" ? 0.000018 : 0.03),
      cacheHitRate: usage.cacheHitRate === undefined ? (empty ? null : 0.05) : usage.cacheHitRate,
      cacheHitCalls: usage.cacheHitCalls ?? coverage,
      series: usage.series ?? Array.from({ length: samples }, (_, index) => ({
        startMs: (first + index) * interval,
        ...(index === samples - 1 ? bucket : inactive),
      })),
      calendar: usage.calendar ?? Array.from({ length: 365 }, (_, index) => ({
        startMs: (today - 364 + index) * 86400000,
        ...(index === 364 ? totals : { totalTokens: empty ? 0 : index % 11 * 136, measuredCalls: empty ? 0 : 1, unknownTotalCalls: 0 }),
      })),
    };
  },
  async cancelOverview(requestId: string) {
    overviewCancels.push(requestId);
    await Storage.setItem("fixture.overviewCancels", JSON.stringify(overviewCancels));
    if (await Storage.getItem("fixture.overviewCancelFailure")) throw new Error("fixture overview cancellation failed");
    pendingOverview.get(requestId)?.();
  },
  async discoverChannel(draft: ChannelDraft) {
    const { id, revision, baseUrl, useFullUrl, protocol } = draft;
    const index = discoveries.push(id) - 1;
    await Storage.setItem("fixture.discoveries", JSON.stringify(discoveries));
    await Storage.setItem("fixture.discoveryDraft", JSON.stringify({ id, revision, baseUrl, useFullUrl, protocol }));
    const hasSavedKey = validateDraft(draft, "discovery");
    if (!draft.apiKey.trim() && !hasSavedKey) throw new Error("channel discovery failed");
    await failOnce("discover");
    if (await Storage.getItem("fixture.discoveryFailure")) throw new Error("fixture discovery failure");
    const known = channels.find(channel => channel.id === id)?.models.map(item => item.model) ?? [];
    if (await Storage.getItem("fixture.slowDiscovery")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    const response = JSON.parse(await Storage.getItem("fixture.discoveryResponses") ?? "[]")[index];
    if (response === "error") throw new Error("fixture discovery failure");
    return response ?? Array.from(new Set([...known, "gamma-3", "delta-4"]), id => ({ id }));
  },
  async saveChannel(draft: ChannelDraft, selected: string[]) {
    const { id, name, baseUrl, protocol, useFullUrl } = draft;
    channelWrites.push(id);
    await Storage.setItem("fixture.channelWrites", JSON.stringify(channelWrites));
    if (await Storage.getItem("fixture.slowChannelWrite")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("save");
    if (await Storage.getItem("fixture.modelWriteFailure")) throw new Error("fixture save failure");
    const current = channels.find(channel => channel.id === id);
    const channelId = id || `channel-${channels.length + 1}`;
    validateDraft(draft, "save");
    if (draft.apiKey.trim()) channelKeys.add(channelId);
    const known = new Map(current?.models.map(item => [item.model, item.id]));
    const next = {
      id: channelId, name: name || new URL(baseUrl).host, baseUrl, protocol, useFullUrl, defaultModel: "",
      models: Array.from(new Set([...known.keys(), ...selected]), model => ({
        id: known.get(model) ?? `${channelId}-${model}`, model, selected: selected.includes(model),
      })),
    };
    channels = current ? channels.map(channel => channel.id === id ? next : channel) : [...channels, next];
    models = models.map(row => row.channelId === channelId ? { ...row, protocol } : row);
    for (const model of selected) {
      if (known.has(model)) continue;
      models.push({ id: `${channelId}-${model}`, channelId, name: model, model, protocol, isDefault: false });
    }
    advanceRevision(channelId);
    notify();
  },
  async setDefault(id: string) {
    if (await Storage.getItem("fixture.modelWriteFailure")) throw new Error("fixture default failure");
    models = models.map(model => ({ ...model, isDefault: model.id === id }));
  },
  async clearDefault() {
    await Storage.setItem("fixture.defaultClears", String(++defaultClears));
    if (defaultClears === 1 && await Storage.getItem("fixture.clearFailure")) throw new Error("PRIVATE_DEFAULT_ERROR");
    if (await Storage.getItem("fixture.slowClear")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    models = models.map(model => ({ ...model, isDefault: false }));
  },
  async setModelsEnabled(ids: string[], enabled: boolean) {
    batchWrites.push({ ids, enabled });
    await Storage.setItem("fixture.batchWrites", JSON.stringify(batchWrites));
    if (batchWrites.length === 1 && await Storage.getItem("fixture.batchFailure")) throw new Error("PRIVATE_BATCH_ERROR");
    if (await Storage.getItem("fixture.slowBatch")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (!enabled && models.some(row => row.isDefault && ids.includes(row.id))) throw new Error("DEFAULT_MODEL");
    applySelection(ids, enabled);
  },
  async reorderModels(previous: string[], ordered: string[]) {
    orderWrites.push({ previous, ordered });
    await Storage.setItem("fixture.orderWrites", JSON.stringify(orderWrites));
    if (orderWrites.length === 1 && await Storage.getItem("fixture.orderFailure")) throw new Error("PRIVATE_ORDER_ERROR");
    if (await Storage.getItem("fixture.slowOrder")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    const enabled = new Map(enabledModels().map(row => [row.id, row]));
    if (JSON.stringify([...enabled.keys()]) !== JSON.stringify(previous) || ordered.length !== enabled.size
      || new Set(ordered).size !== enabled.size || ordered.some(id => !enabled.has(id))) throw new Error("INVALID_ORDER");
    let position = 0;
    models = models.map(row => enabled.has(row.id) ? enabled.get(ordered[position++])! : row);
  },
  async globalPricing() {
    const first = ++globalPriceReads === 1;
    await Storage.setItem("fixture.globalPriceReads", String(globalPriceReads));
    if (first && await Storage.getItem("fixture.slowGlobalPriceRead")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (first && await Storage.getItem("fixture.globalPriceReadFailure")) throw new Error("PRIVATE_PRICE_ERROR");
    return currentGlobalPrices();
  },
  async setGlobalPricing(value: ModelPricing) {
    const first = ++globalPriceWrites === 1;
    await Storage.setItem("fixture.globalPriceWrites", String(globalPriceWrites));
    if (first && await Storage.getItem("fixture.slowGlobalPriceWrite")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (first && await Storage.getItem("fixture.globalPriceWriteFailure")) throw new Error("PRIVATE_PRICE_ERROR");
    globalPrices = { ...value };
    await Storage.setItem("fixture.globalPriceSaved", JSON.stringify(value));
  },
  async modelPricing(id: string): Promise<ModelPricingSnapshot> {
    priceReads.push(id);
    await Storage.setItem("fixture.priceReads", JSON.stringify(priceReads));
    if (priceReads.length === 1 && await Storage.getItem("fixture.priceReadFailure")) throw new Error("PRIVATE_PRICE_ERROR");
    if (await Storage.getItem("fixture.slowPriceRead") === id) await new Promise<void>(resolve => setTimeout(resolve, 750));
    const inherited = { ...await currentGlobalPrices(), mode: "inherit" };
    return { modelOverride: modelPrices.get(id), inherited };
  },
  async setModelPricing(id: string, value: ModelPricing) {
    priceWrites.push(id);
    await Storage.setItem("fixture.priceWrites", JSON.stringify(priceWrites));
    if (await Storage.getItem("fixture.slowPriceWrite")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (priceWrites.length === 1 && await Storage.getItem("fixture.priceWriteFailure")) throw new Error("PRIVATE_PRICE_ERROR");
    if (value.mode === "inherit") modelPrices.delete(id);
    else modelPrices.set(id, value);
    await Storage.setItem("fixture.priceSaved", JSON.stringify({ id, ...value }));
  },
  async modelLimits(id: string, version: string): Promise<ModelLimits> {
    limitsReads.push({ id, version });
    await Storage.setItem("fixture.limitsReads", JSON.stringify(limitsReads));
    if (await Storage.getItem("fixture.slowLimitsRead") === id) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("limitsLoad");
    limitsTarget(id, version);
    return { contextWindowTokens: "", maxOutputTokens: "", ...savedLimits.get(id) };
  },
  async setModelLimits(id: string, version: string, limits: ModelLimits): Promise<void> {
    limitsWrites.push({ id, version });
    await Storage.setItem("fixture.limitsWrites", JSON.stringify(limitsWrites));
    if (await Storage.getItem("fixture.slowLimitsWrite") === id) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("limitsSave");
    const contextWindowTokens = limitTokens(limits.contextWindowTokens);
    const maxOutputTokens = limitTokens(limits.maxOutputTokens);
    if (contextWindowTokens && Number(maxOutputTokens) > Number(contextWindowTokens)) throw new Error("model limits conflict");
    const row = limitsTarget(id, version);
    const previous = savedLimits.get(id);
    if ((previous?.contextWindowTokens ?? "") !== contextWindowTokens || (previous?.maxOutputTokens ?? "") !== maxOutputTokens) {
      savedLimits.set(id, { contextWindowTokens, maxOutputTokens });
      advanceRevision(row.channelId);
      notify();
    }
    await Storage.setItem("fixture.limitsSaved", JSON.stringify({ id, contextWindowTokens, maxOutputTokens }));
  },
  async commitSettings() {
    if (++commitReads === 1 && await Storage.getItem("fixture.commitReadFailure")) throw new Error("PRIVATE_COMMIT_ERROR");
    return { ...commitDraft };
  },
  async setCommitSettings(draft: CommitDraft) {
    await Storage.setItem("fixture.commitWrites", String(++commitWrites));
    if (await Storage.getItem("fixture.slowCommitWrite")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (commitWrites === 1 && await Storage.getItem("fixture.commitWriteFailure")) throw new Error("PRIVATE_COMMIT_ERROR");
    commitDraft = { ...draft };
    await Storage.setItem("fixture.commitSaved", JSON.stringify(commitDraft));
  },
  async configureExternalApi(enabled: boolean, port: number, apiKey: string) {
    externalConfigs.push({ enabled, port, hasKey: apiKey.length > 0 });
    await Storage.setItem("fixture.externalConfigs", JSON.stringify(externalConfigs));
    if (enabled) {
      if (host.params.slowExternalStart) await new Promise<void>(resolve => setTimeout(resolve, 750));
      if (await Storage.getItem("fixture.externalStopOnFail") && (externalApi.enabled || externalApi.running)) {
        externalApi = { ...externalApi, running: false, stopping: false, listeningPort: null };
        notify();
      }
      await failOnce("externalStart");
      const validPort = Number.isInteger(port) && (port === 0 || (port >= 1024 && port <= 65535));
      const validKey = apiKey === "" ? externalApi.hasApiKey : /^[A-Za-z0-9_-]{32,128}$/.test(apiKey);
      if (!validPort || !validKey) throw new Error("invalid external settings");
      externalGeneration++;
      externalApi = {
        enabled: true,
        running: true,
        stopping: false,
        configuredPort: port,
        listeningPort: port || 49221,
        hasApiKey: true,
        error: null,
      };
      notify();
      return;
    }
    await failOnce("externalStop");
    const generation = externalGeneration;
    if (externalApi.running || externalApi.enabled) {
      externalApi = { ...externalApi, stopping: true };
      notify();
    }
    if (host.params.holdExternalStop) await new Promise<void>(resolve => {
      const release = host.on("releaseExternalStop", () => { release(); resolve(); });
    });
    else if (host.params.slowExternalStop) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (externalGeneration !== generation) return;
    externalApi = {
      ...externalApi,
      enabled: false,
      running: false,
      stopping: false,
      configuredPort: port,
      listeningPort: null,
      error: null,
    };
    notify();
  },
  async setCursorEnabled(enabled: boolean) {
    cursorWrites.push(enabled);
    await Storage.setItem("fixture.cursorWrites", JSON.stringify(cursorWrites));
    if (!enabled) {
      const failure = await Storage.getItem("fixture.disableFailure");
      if (failure && cursorWrites.length === 1) {
        if (failure === "off") {
          cursor = { ...initialCursor };
          notify();
        }
        throw new Error("PRIVATE_CURSOR_DISABLE_ERROR");
      }
      if (await Storage.getItem("fixture.slowDisable")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    }
    if (await Storage.getItem("fixture.cursorFailure")) {
      await new Promise<void>(resolve => setTimeout(() => resolve(), 1000));
      throw new Error("fixture switch failure");
    }
    if (enabled && caState !== "ready") throw new Error("ca trust required");
    cursor = { ...initialCursor, cursorEnabled: enabled };
  },
  async testModel({ id, testVersion }: Snapshot["models"][number], requireDefault: boolean, kind: string) {
    if (kind !== "text" && kind !== "tool" && kind !== "image") throw new Error("invalid model test kind");
    if (testInProgress) throw new Error("test in progress");
    const selected = enabledModels().map(testTarget).find(model => model.id === id);
    if (!selected?.origin || selected.testVersion !== testVersion || requireDefault && !selected.isDefault) {
      throw new Error("model test target changed");
    }
    if (selected.channelId && !channelKeys.has(selected.channelId)) throw new Error("model test failed");
    tests.push(id);
    testKinds.push(kind);
    lastTest = {
      id: kind === "text" ? `test-${tests.length}` : `model-test-${kind}-${tests.length}`,
      conversationId: "", model: selected.model, protocol: selected.protocol, selectionReason: "test_target",
      modelId: id, route: "model_test", status: "running", sendState: "send_started", createdMs: Date.now() - 1, durationMs: -1, inputTokens: -1, outputTokens: -1, estimatedCostUsd: -1,
    };
    await Storage.setItem("fixture.tests", JSON.stringify(tests));
    await Storage.setItem("fixture.testKinds", JSON.stringify(testKinds));
    try {
      await failOnce("test");
    } catch (error) {
      lastTest = { ...lastTest, status: "error", sendState: "failed_before_send" };
      notify();
      return { callId: lastTest.id, status: "failed", issue: error instanceof Error ? error.message : "model test failed" };
    }
    notify();
    if (await Storage.getItem("fixture.failed")) {
      lastTest = { ...lastTest, status: "error", sendState: "response_received", httpStatus: 503 };
      notify();
      return { callId: lastTest.id, status: "failed", issue: "model test failed" };
    }
    const passed = await Storage.getItem("fixture.slow") ? await new Promise<boolean>(resolve => {
      const timer = setTimeout(() => resolve(true), 2000);
      stopTest = () => {
        clearTimeout(timer);
        resolve(false);
      };
    }) : true;
    stopTest = undefined;
    lastTest = { ...lastTest, status: passed ? "completed" : "cancelled", sendState: passed ? "response_received" : "send_started" };
    notify();
    if (!passed) return { callId: lastTest.id, status: "cancelled" };
    const metrics: Partial<ModelTestMetrics> = JSON.parse(await Storage.getItem("fixture.testMetrics") ?? "{}");
    return {
      callId: lastTest.id, status: "ok",
      metrics: {
        firstValidResponseMs: await Storage.getItem("fixture.missingFirstEvent") ? null : 80,
        durationMs: 1250, outputTokens: "120", tokensPerSecond: 96,
        tokensEstimated: !!await Storage.getItem("fixture.estimatedTest"),
        ...metrics,
      },
    };
  },
  async cancelTest() {
    stopTest?.();
  },
  async shutdown() {
    externalApi = { ...externalApi, running: false, stopping: false, listeningPort: null };
    stopDiagnostics?.();
    stopStorage?.();
    if (await Storage.getItem("fixture.slowShutdown")) await new Promise<void>(resolve => setTimeout(resolve, 1000));
    await Storage.setItem("fixture.shutdown", "done");
  },
};

void Promise.all([
  Storage.getItem("fixture.noDefault"), Storage.getItem("fixture.observed"), Storage.getItem("fixture.windowCalls"),
  Storage.getItem("fixture.live"), Storage.getItem("fixture.unsupportedMode"), Storage.getItem("fixture.cursorAppState"),
  Storage.getItem("fixture.empty"), Storage.getItem("fixture.startupFailed"), Storage.getItem("fixture.history"),
  Storage.getItem("fixture.logFailed"), Storage.getItem("fixture.unknownUsage"), Storage.getItem("fixture.pricing"),
  Storage.getItem("fixture.unassigned"), Storage.getItem("fixture.official"), Storage.getItem("fixture.identifiers"),
  Storage.getItem("fixture.orderCatalog"), Storage.getItem("fixture.orderChanged"), Storage.getItem("fixture.requestParameters"),
  Storage.getItem("fixture.selectionReason"), Storage.getItem("fixture.gitCommits"),
  Storage.getItem("fixture.commitDraft"),
  Storage.getItem("fixture.missingKey"), Storage.getItem("fixture.alphaHistory"), Storage.getItem("fixture.metricSamples"),
  Storage.getItem("fixture.metricPartial"), Storage.getItem("fixture.calls"),
  Storage.getItem("fixture.caState"), Storage.getItem("fixture.caInstallCommand"), Storage.getItem("fixture.proxySettingsApplied"),
  Storage.getItem("fixture.externalApi"),
]).then(([unset, observed, windows, changes, unsupported, appState, empty, failed, historySize, failedLog, missing, prices, unassigned, official, identifiers, orderCatalog, orderChanged, parameters, selectionReason, gitCommits, draft, missingKey, alphaHistory, metricSamples, metricPartial, calls, initialCaState, initialCaCommand, settingsApplied, initialExternal]) => {
  if (initialCaState) {
    caState = initialCaState;
    caInstallCommand = initialCaCommand ?? (initialCaState === "untrusted" ? defaultCaCommand : null);
  } else if (initialCaCommand) {
    caInstallCommand = initialCaCommand;
  }
  if (settingsApplied === "no") proxySettingsApplied = false;
  if (initialExternal) externalApi = { ...defaultExternalApi, ...JSON.parse(initialExternal) };
  if (metricSamples === "yes" || metricPartial === "yes") prepareMetricSamples(metricPartial === "yes");
  if (calls) {
    const rows: Array<Partial<FixtureCall> & Pick<CallRow, "id" | "conversationId" | "route">> = JSON.parse(calls);
    history.splice(0, history.length, ...rows.map((row, index) => ({ ...history[0], createdMs: recent - index * 1000, ...row })));
  }
  if (missingKey) {
    for (const id of missingKey.split(",")) channelKeys.delete(id.trim());
  }
  if (draft) commitDraft = JSON.parse(draft);
  if (gitCommits) {
    windowCalls.push(
      { ...history[0], id: "commit-message-current", conversationId: "", route: "git_commit", selectionReason: "commit_setting" },
      { ...history[0], id: "commit-message-legacy", conversationId: "", route: "local_byok", selectionReason: null },
    );
  }
  if (parameters) {
    const { reasoningEffort, fast } = JSON.parse(parameters);
    history[0] = { ...history[0], reasoningEffort, fast };
  }
  if (official) history[0] = { ...history[0], id: "cursor:one", modelId: undefined, route: "cursor_official", protocol: "cursor-run-sse", selectionReason: null, reasoningEffort: null, fast: null, totalTokens: null };
  if (official === "collision") {
    history[0] = { ...history[0], model: history[1].model, destination: null, responseModelId: null, ttftMs: null,
      inputTokens: -1, outputTokens: -1, estimatedCostUsd: -1 };
    history[1] = { ...history[1], id: history[0].id };
    host.on("removeOfficialTrace", () => {
      if (history[0]?.route !== "cursor_official") return;
      history.shift();
      notify();
    });
  }
  if (selectionReason != null) history[0] = { ...history[0], selectionReason };
  if (identifiers) {
    const { id, conversationId, route } = JSON.parse(identifiers);
    history[0] = { ...history[0], id, conversationId, route };
  }
  unknownUsage = !!missing;
  pricing = prices ?? "";
  if (pricing === "missing") history[0].estimatedCostUsd = -1;
  if (pricing === "subcent") history[0].estimatedCostUsd = 0.000197;
  if (pricing === "partial-zero") history[0].estimatedCostUsd = 0;
  if (unknownUsage) {
    history[0] = { ...history[0], status: "interrupted", sendState: "unknown", durationMs: -1, inputTokens: -1, outputTokens: -1, totalTokens: null, estimatedCostUsd: -1 };
    history[1] = { ...history[1], status: "cancelled", sendState: "send_started" };
  }
  startupFailed = !!failed;
  logFailed = !!failedLog;
  cursorAppState = appState ?? "unknown";
  live = !!changes;
  if (live) backgroundCall();
  if (windows) {
    for (const route of ["cursor_editor", "cursor_agents_window"]) {
      windowCalls.push({
        id: `sample-${windowCalls.length}`, conversationId: "shared", model: "alpha-1", route, status: "completed", sendState: "response_received",
        protocol: "openai-responses", destination: "west.invalid", responseModelId: `alias-${"long-".repeat(20)}snapshot`, ttftMs: 13, httpStatus: 200,
        modelId: "alpha", createdMs: recent + 1000, durationMs: 600, inputTokens: 32, outputTokens: 8, estimatedCostUsd: 0.00036,
      });
    }
  }
  if (historySize) {
    history.length = Math.min(history.length, Number(historySize));
    const createdMs = recent - (alphaHistory ? 366 * 86_400_000 : 0);
    for (let index = 4; index <= Number(historySize); index++) {
      history.push({
        ...history[(index - 1) % 3], id: `call-${index}`, model: `model-${index}`, conversationId: `session-${index}`,
        modelId: alphaHistory ? "alpha" : `fixture-${index}`, createdMs: createdMs - index * 10000,
      });
    }
  }
  if (empty) {
    models = [];
    channels = [];
    channelKeys.clear();
  }
  if (unassigned) models.push({ ...models[0], channelId: "", id: "legacy", isDefault: false });
  if (orderCatalog) {
    if (orderCatalog === "same") {
      channels[1] = { ...channels[1], name: channels[0].name, protocol: channels[0].protocol, baseUrl: `${channels[0].baseUrl}/other-path` };
      models[1] = { ...models[1], protocol: channels[1].protocol };
    }
    for (let index = 0; index < 12; index++) {
      const channel = channels[index % 2];
      const model = `shared-${"long-".repeat(30)}${Math.floor(index / 2)}`;
      channel.models.push({ id: `shared-${index}`, model, selected: true });
      models.push({ id: `shared-${index}`, channelId: channel.id, name: model, model, protocol: channel.protocol, isDefault: false });
    }
  }
  if (orderChanged) setTimeout(() => { models = [...models].reverse(); notify(); }, 500);
  void Promise.all([
    Storage.getItem("fixture.testChanged"), Storage.getItem("fixture.batchChanged"), Storage.getItem("fixture.missedChange"),
  ]).then(([test, batch, missed]) => {
    const change = batch ? "default" : test;
    if (!change) return;
    function changeTarget(change: string) {
      testChange = change;
      if (change === "default") models = models.map(row => ({ ...row, isDefault: row.id === "beta" }));
      if (change === "origin") channels[0] = { ...channels[0], baseUrl: "http://other.invalid:8080/private" };
      if (change === "path") channels[0] = { ...channels[0], baseUrl: "https://north.invalid/private" };
      if (change === "name") channels[0] = { ...channels[0], name: "Renamed" };
      if (change === "fullUrl") channels[0] = { ...channels[0], useFullUrl: true };
      if (change === "protocol") {
        channels[0] = { ...channels[0], protocol: "openai-responses" };
        models[0] = { ...models[0], protocol: channels[0].protocol };
      }
      if (["origin", "protocol", "path", "fullUrl"].includes(change)) channelKeys.add("north");
      if (change === "channelRemoved") {
        channels = channels.filter(channel => channel.id !== "north");
        channelKeys.delete("north");
      }
      if (["origin", "protocol", "path", "fullUrl", "name", "version"].includes(change)) advanceRevision("north");
      if (change === "removed" || change === "selectionRoundTrip") applySelection(["alpha"], false);
      if (change === "selectionRoundTrip") applySelection(["alpha"], true);
      if (!missed) notify();
    }
    if (host.params.deferModelChange) host.on("changeModel", () => changeTarget(change));
    else setTimeout(() => changeTarget(change), 500);
  });
  if (unset) models = models.map(model => ({ ...model, isDefault: false }));
  if (observed || unsupported) {
    cursor = {
      cursorEnabled: true,
      editorInferenceObserved: observed === "editor",
      editorUnsupportedMode: unsupported === "editor",
    };
  }
  return startDesktop(gateway);
});
