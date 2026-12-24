import type {
  AgentsWindowPatchState,
  AskQuestionSettings,
  BackupExportRequest,
  BackupExportResult,
  BackupImportRequest,
  BackupImportResult,
  BackupInspectResult,
  CallStorageInfo,
  CaState,
  CaTrustInstallOutcome,
  ContextPreset,
  GrokCliSettings,
  HarnessState,
  ImageGenPatch,
  ImageGenState,
  ModelsState,
  SearchProviderView,
  SubagentMode,
  WebToolsPatch,
  WebToolsState,
} from "cursor-byok/native";
import { fontScale, host, OffscreenCanvas, Storage } from "nsh";
import { setLocale } from "nsh/i18n";
import { trimCallSearch } from "../screens/CallFormat";
import { startDesktop } from "../shell/Application";
import type {
  AdvancedGateway,
  AdvancedSnapshot,
  CallAttempt,
  CallExportDialog,
  CallExportResult,
  CallPage,
  CallQuery,
  CallRow,
  CallScope,
  ChannelDraft,
  ChannelKeyDraft,
  ChannelKeySummary,
  ChannelRow,
  CursorProxyState,
  DesktopGateway,
  DiscoveredKeyGroup,
  DiscoveredModel,
  ModelContextHint,
  ModelLimits,
  ModelPricing,
  ModelPricingSnapshot,
  ModelTestMetrics,
  RemoteSshHost,
  RemoteSshRemoveResult,
  Snapshot,
  TakeoverDiagnostic,
  Usage,
} from "../shell/GatewayTypes";
import type { UpdaterDriver } from "../shell/Updater";

if (host.params.trackIntervals) {
  const realSetInterval = globalThis.setInterval;
  const realClearInterval = globalThis.clearInterval;
  const active = new Set<number>();
  let ticks = 0;
  const record = () => {
    void Storage.setItem("fixture.activeIntervals", String(active.size));
    void Storage.setItem("fixture.intervalTicks", String(ticks));
  };
  record();
  globalThis.setInterval = ((callback: (...args: unknown[]) => void, delay?: number, ...args: unknown[]) => {
    const id = realSetInterval(() => {
      ticks++;
      record();
      callback(...args);
    }, delay);
    active.add(id);
    record();
    return id;
  }) as typeof setInterval;
  globalThis.clearInterval = ((id?: number) => {
    if (id !== undefined) active.delete(id);
    realClearInterval(id);
    record();
  }) as typeof clearInterval;
}

let channels: Omit<ChannelRow, "revision" | "hasEnabledGrant">[] = [
  { id: "north", enabled: true, name: "North", protocol: "openai-chat", baseUrl: "https://north.invalid", useFullUrl: false, models: [{ id: "alpha", model: "alpha-1", selected: true }], defaultModel: "alpha-1" },
  { id: "south", enabled: true, name: "South", protocol: "anthropic", baseUrl: "https://south.invalid", useFullUrl: false, models: [{ id: "beta", model: "beta-2", selected: true }], defaultModel: "" },
];
type FixtureModel = Omit<Snapshot["models"][number], "origin" | "testVersion" | "contextWindowTokens">;
let models: FixtureModel[] = [
  { id: "alpha", channelId: "north", enabled: true, name: "Alpha", model: "alpha-1", protocol: "openai-chat", isDefault: false },
  { id: "beta", channelId: "south", enabled: true, name: "Beta", model: "beta-2", protocol: "anthropic", isDefault: false },
];
let configuredDefault: string | null = "alpha";
let diagnoseOverride: (Partial<TakeoverDiagnostic> & { slowMs?: number | null }) | null = null;
const discoveries: string[] = [];
let testChange = "";
const tests: string[] = [];
const channelWrites: string[] = [];
const channelRevisions = new Map<string, number>();
const channelTestRevisions = new Map<string, number>();
let nextFixtureKeyId = 1;
interface FixtureKeyRecord {
  id: string;
  label: string;
  secret: string;
  enabled: boolean;
  models?: string[] | null;
}
function maskFixtureSecret(secret: string): string {
  return secret.length <= 8 ? "••••" : `${secret.slice(0, 4)}••••${secret.slice(-4)}`;
}
const channelKeys = new Map<string, FixtureKeyRecord[]>([
  ["north", [{ id: "key-north-1", label: "Key 1", secret: "fixture-north-key", enabled: true, models: null }]],
  ["south", [{ id: "key-south-1", label: "Key 1", secret: "fixture-south-key", enabled: true, models: null }]],
]);
function hasEnabledFixtureKey(channelId: string): boolean {
  return (channelKeys.get(channelId) ?? []).some(key => key.enabled && key.secret.trim().length > 0);
}
function fixtureKeySummaries(channelId: string): ChannelKeySummary[] {
  return (channelKeys.get(channelId) ?? []).map(key => ({
    id: key.id,
    label: key.label,
    maskedSecret: maskFixtureSecret(key.secret),
    enabled: key.enabled,
    models: key.models ?? null,
  }));
}
const modelPrices = new Map<string, ModelPricing>();
const priceReads: string[] = [];
const priceWrites: string[] = [];
const unknownPricing: ModelPricing = {
  mode: "unknown",
  inputPerMillion: "",
  outputPerMillion: "",
  cacheReadPerMillion: "",
  cacheWritePerMillion: "",
};
const savedLimits = new Map<string, ModelLimits>();
const savedDisplayNames = new Map<string, string>();
const savedDefaultContexts = new Map<string, string>();
const savedDefaultEfforts = new Map<string, string>();
const savedFast = new Map<string, boolean>();
const savedDefaultFast = new Map<string, boolean>();
const declaredLimits = new Map<string, string>();
const limitsReads: { id: string; version: string }[] = [];
const limitsWrites: { id: string; version: string }[] = [];
const attemptReads: string[] = [];
let attemptsFailed = false;
let testInProgress = false;
const activeTests = new Map<string, () => void>();
let stopExport: (() => void) | undefined;
let exportFailed = false;
let cancelExportFailed = false;
type FixtureCall = CallRow & { modelId?: string };
let aggregateSamples = false;
const testCalls: FixtureCall[] = [];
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
const defaultCaCommand = "sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain '/Users/fixture/cursor-byok-ca.crt'";
const initialCursor = {
  cursorEnabled: false,
  editorInferenceObserved: false,
  editorUnsupportedMode: false,
};
let cursor = { ...initialCursor };
let defaultContextWindow = "200k";
let caState: string | null = "ready";
let caInstallCommand: string | null = null;
let caInstallOutcome: CaTrustInstallOutcome = "trusted";
let caInstallSlowMs = 0;
let proxyUrl = "http://127.0.0.1:49152";
let caInits = 0;
let fixtureAgentsWindowState: AgentsWindowPatchState = "disabled";
let agentsWindowPermissionMode: "none" | "macos" | "terminal" = "none";
let agentsWindowSlowMs = 0;
let advancedSnapshotSlowMs = 0;
let agentsWindowRunStaysPending = false;
let agentsWindowStaleCaBeforeDelay = false;
let harnessCaOverride: string | null = null;
let externalAgentsWindowOverride: Partial<HarnessState["agentsWindow"]> | null = null;
let remoteSshHostsList: RemoteSshHost[] = [];
let remoteSshListReads = 0;
let nextRemoteSshListError: string | null = null;
const remoteSshOps: string[] = [];
const cursorWrites: boolean[] = [];
let cursorAppState = "unknown";
const listeners = new Set<{ listener: () => void; cursorState?: (state: string) => void }>();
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

const pendingFailOnce = new Set<string>();

async function failOnce(operation: string) {
  const key = `fixture.${operation}Error`;
  if (pendingFailOnce.has(key)) return;
  pendingFailOnce.add(key);
  try {
    const reason = await Storage.getItem(key);
    if (!reason) return;
    await Storage.removeItem(key);
    throw new Error(reason);
  } finally {
    pendingFailOnce.delete(key);
  }
}

function selectedCalls(scope?: CallScope | null) {
  const rows = [...testCalls, ...windowCalls, ...history];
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

function allModels(): FixtureModel[] {
  return models.map(row => {
    const customName = savedDisplayNames.get(row.id);
    const name = customName || row.name;
    if (!row.channelId) return { ...row, name, enabled: row.enabled !== false };
    const channel = channels.find(item => item.id === row.channelId);
    const entry = channel?.models.find(item => item.id === row.id);
    const enabled = entry ? entry.selected : row.enabled !== false;
    return { ...row, name, enabled };
  });
}

function enabledModels() {
  return allModels().filter(row => {
    if (row.enabled === false) return false;
    if (!row.channelId) return true;
    const channel = channels.find(item => item.id === row.channelId);
    return !!channel && channel.enabled !== false && channel.models.some(item => item.id === row.id && item.selected);
  });
}

function channelRevision(id: string) {
  return `${id}:${channelRevisions.get(id) ?? 0}`;
}

function advanceRevision(id: string, preserveTestVersion = false) {
  channelRevisions.set(id, (channelRevisions.get(id) ?? 0) + 1);
  if (!preserveTestVersion) {
    channelTestRevisions.set(id, (channelTestRevisions.get(id) ?? 0) + 1);
  }
}

function applySelection(ids: string[], enabled: boolean) {
  channels = channels.map(channel => {
    if (!channel.models.some(row => ids.includes(row.id) && row.selected !== enabled)) return channel;
    advanceRevision(channel.id);
    return { ...channel, models: channel.models.map(row => ids.includes(row.id) ? { ...row, selected: enabled } : row) };
  });
}

function isChannelActive(channelId: string): boolean {
  if (!channelId) return true;
  const channel = channels.find(item => item.id === channelId);
  return !!channel && channel.enabled !== false;
}

function isChannelGranted(channelId: string): boolean {
  if (!channelId) return true;
  const channel = channels.find(item => item.id === channelId);
  return !!channel?.readOnly || hasEnabledFixtureKey(channelId);
}

function effectiveDefaultId(candidateModels = allModels()): string {
  const activeModels = candidateModels.filter(row => row.enabled !== false && isChannelActive(row.channelId));
  const grantModels = activeModels.filter(row => isChannelGranted(row.channelId));
  if (configuredDefault && grantModels.some(row => row.id === configuredDefault)) return configuredDefault;
  if (grantModels[0]) return grantModels[0].id;
  if (configuredDefault && activeModels.some(row => row.id === configuredDefault)) return configuredDefault;
  return activeModels[0]?.id ?? "";
}

function effectiveLimits(id: string): ModelLimits {
  const displayName = savedDisplayNames.get(id) ?? "";
  const defaultContext = savedDefaultContexts.get(id) ?? "";
  const defaultEffort = savedDefaultEfforts.get(id) ?? "";
  const fast = savedFast.get(id) ?? true;
  const defaultFast = fast && (savedDefaultFast.get(id) ?? false);
  const manual = savedLimits.get(id);
  if (manual) return { ...manual, displayName, defaultContext, defaultEffort, fast, defaultFast };
  return { displayName, contextWindowTokens: declaredLimits.get(id) ?? "", maxOutputTokens: "", defaultContext, defaultEffort, fast, defaultFast };
}

host.on("changeChannel", ({ id, silent }: { id: string; silent?: boolean }) => {
  advanceRevision(id);
  if (!silent) notify();
});

host.on("notifyChange", notify);

host.on("cursorAppChanged", (state: string) => {
  cursorAppState = state;
  listeners.forEach(subscription => subscription.cursorState?.(state));
});

host.on("setCaState", ({ state, command, silent, harnessCa }: { state: string | null; command?: string | null; silent?: boolean; harnessCa?: string | null }) => {
  caState = state;
  if (harnessCa !== undefined) harnessCaOverride = harnessCa;
  caInstallCommand = command !== undefined ? command : state === "untrusted" ? defaultCaCommand : null;
  if (!silent) notify();
});

host.on("setLocale", (locale: string | null) => {
  setLocale(locale);
});

host.on("setCaInstallOutcome", ({ outcome, slowMs }: { outcome: CaTrustInstallOutcome; slowMs?: number }) => {
  caInstallOutcome = outcome;
  if (slowMs !== undefined) caInstallSlowMs = slowMs;
});

host.on("setAgentsWindowPermissionMode", ({ mode, slowMs, runStaysPending, staleCaBeforeDelay }: { mode: "none" | "macos" | "terminal"; slowMs?: number; runStaysPending?: boolean; staleCaBeforeDelay?: boolean }) => {
  agentsWindowPermissionMode = mode;
  if (slowMs !== undefined) agentsWindowSlowMs = slowMs;
  if (runStaysPending !== undefined) agentsWindowRunStaysPending = runStaysPending;
  if (staleCaBeforeDelay !== undefined) agentsWindowStaleCaBeforeDelay = staleCaBeforeDelay;
});

host.on("setAdvancedSnapshotDelay", ({ slowMs }: { slowMs: number }) => {
  advancedSnapshotSlowMs = slowMs;
});

host.on("setAgentsWindowError", ({ target, reason }: { target: "enable" | "run"; reason?: string | null }) => {
  const key = target === "enable" ? "fixture.advancedAgentsWindowError" : "fixture.advancedAgentsWindowRunError";
  if (reason) void Storage.setItem(key, reason);
  else void Storage.removeItem(key);
});

host.on("setAgentsWindowExternalState", (patch: Partial<HarnessState["agentsWindow"]>) => {
  externalAgentsWindowOverride = { ...patch };
  if (patch.state) fixtureAgentsWindowState = patch.state;
});

host.on("setCaInstallError", (reason?: string | null) => {
  if (reason) void Storage.setItem("fixture.caInitError", reason);
  else void Storage.removeItem("fixture.caInitError");
});

host.on("setRemoteSshHosts", ({ hosts, listError }: { hosts?: RemoteSshHost[]; listError?: string | null }) => {
  if (hosts) remoteSshHostsList = hosts.map(item => ({ ...item }));
  if (listError !== undefined) nextRemoteSshListError = listError;
});

host.on("setDiagnoseTakeoverError", (reason?: string | null) => {
  if (reason) void Storage.setItem("fixture.diagnoseTakeoverError", reason);
  else void Storage.removeItem("fixture.diagnoseTakeoverError");
});

host.on("setDiagnoseOverride", (patch: (Partial<TakeoverDiagnostic> & { slowMs?: number | null }) | null) => {
  diagnoseOverride = patch ? { ...patch } : null;
});

host.on("setToggleError", ({ target, reason }: { target: "channel" | "model"; reason?: string | null }) => {
  const key = target === "channel" ? "fixture.setChannelEnabledError" : "fixture.setModelEnabledError";
  if (reason) void Storage.setItem(key, reason);
  else void Storage.removeItem(key);
});

host.on("setCursorState", ({ enabled, silent }: { enabled: boolean; silent?: boolean }) => {
  cursor = { ...initialCursor, cursorEnabled: enabled };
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
  const sameHost = !!current && (() => {
    const left = URL.parse(current.baseUrl);
    const right = URL.parse(draft.baseUrl);
    return !!left?.host && !!right?.host && left.protocol === right.protocol && left.host === right.host;
  })();
  const savedKeys = current ? (channelKeys.get(current.id) ?? []) : [];
  const hasUsableDraftKey = !!draft.apiKey.trim() || !!draft.apiKeys?.some(key => key.enabled && (
    key.secret.trim().length > 0 || (sameHost && !!key.id && savedKeys.some(saved => saved.id === key.id))
  ));
  if (!sameScope && !hasUsableDraftKey) throw new Error("credentials unavailable");
  return sameHost && hasEnabledFixtureKey(current.id);
}

function testTarget(row: FixtureModel) {
  const channel = channels.find(channel => channel.id === row.channelId);
  const changed = row.id === "alpha" ? testChange : "";
  const origin = changed === "unknown" ? "" : new URL(channel?.baseUrl ?? "https://unassigned.invalid").origin;
  const revision = channelTestRevisions.get(row.channelId) ?? 0;
  const savedWindow = effectiveLimits(row.id).contextWindowTokens;
  const contextWindowTokens = savedWindow ? Number(savedWindow) : null;
  return { ...row, origin, contextWindowTokens, testVersion: `${row.id}:${row.protocol}:${origin}:${revision}` };
}

function limitsTarget(id: string, version: string) {
  const row = allModels().find(model => model.id === id);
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
    caState: caState as string,
    settingsApplied: active,
    proxyUrl: active ? proxyUrl : null,
    caInstallCommand: caState === "ready" ? null : caInstallCommand,
    observedRequests: cursor.editorInferenceObserved ? 3 : 0,
    lastObservedAtMs: cursor.editorInferenceObserved ? Date.now() - 5_000 : null,
    lastObservedPath: cursor.editorInferenceObserved ? "/aiserver.v1.InferenceService/RunInferenceSSE" : null,
  };
}

interface AdvancedFixtureConfig {
  preferredProxyPort?: number | null;
  agentsWindow?: Partial<HarnessState["agentsWindow"]>;
  agentsWindowPermissionMode?: "none" | "macos" | "terminal";
  grokCli?: Partial<HarnessState["grokCli"]>;
  models?: Partial<ModelsState>;
  webTools?: Partial<WebToolsState>;
  imageGen?: Partial<ImageGenState>;
  callDetailed?: boolean;
  callStorage?: Partial<CallStorageInfo>;
  backupExportPath?: string | null;
  backupImportPath?: string | null;
}

function applySecretPatch(
  current: { has: boolean; masked: string },
  patch: string | null | undefined,
): { has: boolean; masked: string } {
  if (patch === undefined || patch === null) return current;
  if (patch === "") return { has: false, masked: "" };
  return { has: true, masked: `${patch.slice(0, 4)}…` };
}

function createMockAdvancedGateway(config: AdvancedFixtureConfig = {}): AdvancedGateway {
  const advancedOps: string[] = [];
  const recordOp = async (entry: string) => {
    advancedOps.push(entry);
    await Storage.setItem("fixture.advancedOps", JSON.stringify(advancedOps));
  };

  let preferredProxyPort: number | null = config.preferredProxyPort ?? null;
  let agentsWindowState: HarnessState["agentsWindow"] = {
    state: fixtureAgentsWindowState,
    targetPaths: ["/Applications/Cursor.app/Contents/Resources/app/out/daemon.cjs"],
    pendingAction: null,
    manualCommand: null,
    canRunInTerminal: false,
    canOpenAppManagement: true,
    ...config.agentsWindow,
  };
  fixtureAgentsWindowState = agentsWindowState.state;
  if (config.agentsWindowPermissionMode) {
    agentsWindowPermissionMode = config.agentsWindowPermissionMode;
  }
  let grokCliState: HarnessState["grokCli"] = {
    supported: true,
    installed: false,
    rcPath: "/Users/fixture/.zshrc",
    command: "source ~/.zshrc",
    directOverride: false,
    ...config.grokCli,
    settings: {
      promptSuggestions: true,
      promptSuggestionsModel: null,
      promptSuggestionsReasoningEffort: null,
      turnSummary: true,
      titleRefresh: true,
      sessionRecap: true,
      sessionSummaryModel: null,
      sessionSummaryReasoningEffort: null,
      ...config.grokCli?.settings,
    },
  };
  let advancedModels: Omit<ModelsState, "defaultContext" | "defaultModel"> = {
    autoReviewModel: config.models?.autoReviewModel ?? null,
    autoReviewReasoningEffort: config.models?.autoReviewReasoningEffort ?? null,
    commitMessageModel: config.models?.commitMessageModel ?? null,
    commitMessageReasoningEffort: config.models?.commitMessageReasoningEffort ?? null,
    askQuestion: {
      enabledModes: ["agent", "plan"],
      antiToolDescription: false,
      guidance: "decisions",
      antiUserRule: false,
      antiSystemReminder: false,
      autoRejectFirst: false,
      ...config.models?.askQuestion,
    },
    subagentMode: config.models?.subagentMode ?? "async",
    hideOfficialModels: config.models?.hideOfficialModels ?? false,
  };
  let webToolsState: WebToolsState = {
    searchMode: "upstream",
    searchProviders: [],
    searchParallel: false,
    searchMaxResults: 5,
    fetchMode: "upstream",
    fetchProvider: "builtin",
    fetchAndiHasKey: false,
    fetchAndiMaskedKey: "",
    fetchAndiBaseUrl: null,
    fetchJinaHasKey: false,
    fetchJinaMaskedKey: "",
    fetchFirecrawlHasKey: false,
    fetchFirecrawlMaskedKey: "",
    fetchFirecrawlBaseUrl: null,
    ...config.webTools,
  };
  let imageGenState: ImageGenState = {
    mode: "upstream",
    protocol: "openai-images",
    credentialSource: "provider",
    providerId: null,
    model: null,
    baseUrl: null,
    hasApiKey: false,
    maskedApiKey: "",
    ...config.imageGen,
  };
  let callDetailed = config.callDetailed ?? false;
  let callStorage: CallStorageInfo = {
    callCount: config.callStorage?.callCount ?? history.length,
    requestCount: config.callStorage?.requestCount ?? 0,
    chunkCount: config.callStorage?.chunkCount ?? 0,
  };

  function currentHarness(): HarnessState {
    if (externalAgentsWindowOverride) {
      agentsWindowState = { ...agentsWindowState, ...externalAgentsWindowOverride };
      externalAgentsWindowOverride = null;
      fixtureAgentsWindowState = agentsWindowState.state;
    }
    const active = cursor.cursorEnabled && caState === "ready";
    return {
      platform: "macos",
      ca: (harnessCaOverride ?? caState ?? "missing") as CaState,
      integration: cursor.cursorEnabled ? (caState === "ready" ? "enabled" : "degraded") : "disabled",
      settingsApplied: active,
      proxyUrl: active ? proxyUrl : null,
      proxyPort: active ? 49152 : null,
      preferredProxyPort,
      dataDir: "/Users/fixture/.cursor-byok",
      caInstallCommand: caState === "ready" ? null : caInstallCommand,
      agentsWindow: { ...agentsWindowState, targetPaths: [...agentsWindowState.targetPaths] },
      grokCli: { ...grokCliState, settings: { ...grokCliState.settings } },
      observedRequests: cursor.editorInferenceObserved ? 3 : 0,
      lastObservedAtMs: cursor.editorInferenceObserved ? Date.now() - 5_000 : null,
      lastObservedPath: cursor.editorInferenceObserved ? "/aiserver.v1.InferenceService/RunInferenceSSE" : null,
    };
  }

  function currentModelsState(): ModelsState {
    return {
      ...advancedModels,
      askQuestion: { ...advancedModels.askQuestion, enabledModes: [...advancedModels.askQuestion.enabledModes] },
      defaultContext: defaultContextWindow as ContextPreset,
      defaultModel: configuredDefault,
    };
  }

  function currentSnapshot(): AdvancedSnapshot {
    return {
      harness: currentHarness(),
      models: currentModelsState(),
      webTools: { ...webToolsState, searchProviders: webToolsState.searchProviders.map(item => ({ ...item })) },
      imageGen: { ...imageGenState },
      callDetailed,
      callStorage: { ...callStorage },
    };
  }

  return {
    async snapshot(): Promise<AdvancedSnapshot> {
      const captured = currentSnapshot();
      if (advancedSnapshotSlowMs > 0) {
        await new Promise<void>(resolve => setTimeout(resolve, advancedSnapshotSlowMs));
      }
      await failOnce("advancedSnapshot");
      return captured;
    },
    async setPreferredPort(port: number | null): Promise<HarnessState> {
      await recordOp(`setPreferredPort:${port ?? "null"}`);
      await failOnce("advancedPreferredPort");
      preferredProxyPort = port;
      return currentHarness();
    },
    async setAgentsWindowEnabled(enabled: boolean): Promise<HarnessState> {
      await recordOp(`setAgentsWindowEnabled:${enabled}`);
      const capturedCa = caState;
      if (agentsWindowSlowMs > 0) {
        await new Promise<void>(resolve => setTimeout(resolve, agentsWindowSlowMs));
      }
      await failOnce("advancedAgentsWindow");
      const effectiveCa = agentsWindowStaleCaBeforeDelay ? capturedCa : caState;
      if (enabled && effectiveCa !== "ready") {
        throw new Error("trust the local CA before enabling Agents Window takeover");
      }
      if (enabled && agentsWindowPermissionMode === "macos") {
        agentsWindowState = {
          ...agentsWindowState,
          pendingAction: "apply",
          manualCommand: "sh '/Users/fixture/.cursor-byok/daemon-patch/apply.sh'",
          canRunInTerminal: false,
          canOpenAppManagement: true,
        };
        const result = currentHarness();
        return agentsWindowStaleCaBeforeDelay ? { ...result, ca: capturedCa as CaState } : result;
      }
      if (enabled && agentsWindowPermissionMode === "terminal") {
        agentsWindowState = {
          ...agentsWindowState,
          pendingAction: "apply",
          manualCommand: "sh '/Users/fixture/.cursor-byok/daemon-patch/apply.sh'",
          canRunInTerminal: true,
          canOpenAppManagement: false,
        };
        const result = currentHarness();
        return agentsWindowStaleCaBeforeDelay ? { ...result, ca: capturedCa as CaState } : result;
      }
      agentsWindowState = {
        ...agentsWindowState,
        state: enabled ? "enabled" : "disabled",
        pendingAction: null,
        manualCommand: null,
      };
      fixtureAgentsWindowState = agentsWindowState.state;
      return currentHarness();
    },
    async runAgentsWindowCommand(): Promise<HarnessState> {
      await recordOp("runAgentsWindowCommand");
      const capturedCa = caState;
      if (agentsWindowSlowMs > 0) {
        await new Promise<void>(resolve => setTimeout(resolve, agentsWindowSlowMs));
      }
      await failOnce("advancedAgentsWindowRun");
      const effectiveCa = agentsWindowStaleCaBeforeDelay ? capturedCa : caState;
      if (agentsWindowState.pendingAction === "apply" && effectiveCa !== "ready") {
        throw new Error("trust the local CA before enabling Agents Window takeover");
      }
      if (agentsWindowRunStaysPending) {
        const result = currentHarness();
        return agentsWindowStaleCaBeforeDelay ? { ...result, ca: capturedCa as CaState } : result;
      }
      agentsWindowState = {
        ...agentsWindowState,
        state: agentsWindowState.pendingAction === "restore" ? "disabled" : "enabled",
        pendingAction: null,
        manualCommand: null,
      };
      fixtureAgentsWindowState = agentsWindowState.state;
      return currentHarness();
    },
    async openAppManagementSettings(): Promise<void> {
      await recordOp("openAppManagementSettings");
    },
    async setGrokCliEnabled(enabled: boolean): Promise<HarnessState> {
      await recordOp(`setGrokCliEnabled:${enabled}`);
      await failOnce("advancedGrokCli");
      grokCliState = { ...grokCliState, installed: enabled };
      return currentHarness();
    },
    async setGrokCliSettings(settings: GrokCliSettings): Promise<HarnessState> {
      await recordOp("setGrokCliSettings");
      await failOnce("advancedGrokCliSettings");
      grokCliState = { ...grokCliState, settings: { ...settings } };
      return currentHarness();
    },
    async setHideOfficialModels(hide: boolean): Promise<ModelsState> {
      await recordOp(`setHideOfficialModels:${hide}`);
      await failOnce("advancedHideOfficial");
      advancedModels = { ...advancedModels, hideOfficialModels: hide };
      return currentModelsState();
    },
    async setAutoReviewModel(modelId: string | null): Promise<ModelsState> {
      await recordOp(`setAutoReviewModel:${modelId ?? "null"}`);
      await failOnce("advancedAutoReview");
      advancedModels = { ...advancedModels, autoReviewModel: modelId };
      return currentModelsState();
    },
    async setCommitMessageModel(modelId: string | null): Promise<ModelsState> {
      await recordOp(`setCommitMessageModel:${modelId ?? "null"}`);
      await failOnce("advancedCommitMessage");
      advancedModels = { ...advancedModels, commitMessageModel: modelId };
      return currentModelsState();
    },
    async setAskQuestion(settings: AskQuestionSettings): Promise<ModelsState> {
      await recordOp("setAskQuestion");
      await failOnce("advancedAskQuestion");
      advancedModels = { ...advancedModels, askQuestion: { ...settings, enabledModes: [...settings.enabledModes] } };
      return currentModelsState();
    },
    async setSubagentMode(mode: SubagentMode): Promise<ModelsState> {
      await recordOp(`setSubagentMode:${mode}`);
      await failOnce("advancedSubagentMode");
      advancedModels = { ...advancedModels, subagentMode: mode };
      return currentModelsState();
    },
    async updateWebTools(patch: WebToolsPatch): Promise<WebToolsState> {
      await recordOp("updateWebTools");
      await failOnce("advancedWebTools");
      const existingByKind = new Map(webToolsState.searchProviders.map(item => [item.kind, item]));
      const searchProviders: SearchProviderView[] = patch.searchProviders.map(item => {
        const prev = existingByKind.get(item.kind);
        const secret = applySecretPatch(
          { has: prev?.hasApiKey ?? false, masked: prev?.maskedApiKey ?? "" },
          item.apiKey,
        );
        return {
          kind: item.kind,
          enabled: item.enabled,
          hasApiKey: secret.has,
          maskedApiKey: secret.masked,
          baseUrl: item.baseUrl ?? null,
          modelId: item.modelId ?? null,
          reasoningEffort: item.reasoningEffort ?? null,
          grokProtocol: item.grokProtocol ?? null,
          grokXSearch: item.grokXSearch ?? false,
        };
      });
      const andi = applySecretPatch(
        { has: webToolsState.fetchAndiHasKey, masked: webToolsState.fetchAndiMaskedKey },
        patch.fetchAndiApiKey,
      );
      const jina = applySecretPatch(
        { has: webToolsState.fetchJinaHasKey, masked: webToolsState.fetchJinaMaskedKey },
        patch.fetchJinaApiKey,
      );
      const firecrawl = applySecretPatch(
        { has: webToolsState.fetchFirecrawlHasKey, masked: webToolsState.fetchFirecrawlMaskedKey },
        patch.fetchFirecrawlApiKey,
      );
      webToolsState = {
        searchMode: patch.searchMode,
        searchProviders,
        searchParallel: patch.searchParallel,
        searchMaxResults: patch.searchMaxResults,
        fetchMode: patch.fetchMode,
        fetchProvider: patch.fetchProvider,
        fetchAndiHasKey: andi.has,
        fetchAndiMaskedKey: andi.masked,
        fetchAndiBaseUrl: patch.fetchAndiBaseUrl ?? null,
        fetchJinaHasKey: jina.has,
        fetchJinaMaskedKey: jina.masked,
        fetchFirecrawlHasKey: firecrawl.has,
        fetchFirecrawlMaskedKey: firecrawl.masked,
        fetchFirecrawlBaseUrl: patch.fetchFirecrawlBaseUrl ?? null,
      };
      return { ...webToolsState, searchProviders: webToolsState.searchProviders.map(item => ({ ...item })) };
    },
    async updateImageGen(patch: ImageGenPatch): Promise<ImageGenState> {
      await recordOp("updateImageGen");
      await failOnce("advancedImageGen");
      const secret = applySecretPatch(
        { has: imageGenState.hasApiKey, masked: imageGenState.maskedApiKey },
        patch.apiKey,
      );
      imageGenState = {
        mode: patch.mode,
        protocol: patch.protocol,
        credentialSource: patch.credentialSource,
        providerId: patch.providerId ?? null,
        model: patch.model ?? null,
        baseUrl: patch.baseUrl ?? null,
        hasApiKey: secret.has,
        maskedApiKey: secret.masked,
      };
      return { ...imageGenState };
    },
    async setCallDetailed(detailed: boolean): Promise<{ detailed: boolean; storage: CallStorageInfo }> {
      await recordOp(`setCallDetailed:${detailed}`);
      await failOnce("advancedCallDetailed");
      callDetailed = detailed;
      return { detailed: callDetailed, storage: { ...callStorage } };
    },
    async clearCallDetails(): Promise<{ detailed: boolean; storage: CallStorageInfo }> {
      await recordOp("clearCallDetails");
      await failOnce("advancedClearCallDetails");
      callStorage = { ...callStorage, requestCount: 0, chunkCount: 0 };
      return { detailed: callDetailed, storage: { ...callStorage } };
    },
    async clearAllCalls(): Promise<{ detailed: boolean; storage: CallStorageInfo }> {
      await recordOp("clearAllCalls");
      await failOnce("advancedClearAllCalls");
      history.splice(0, history.length);
      windowCalls.splice(0, windowCalls.length);
      testCalls.splice(0, testCalls.length);
      callStorage = { callCount: 0, requestCount: 0, chunkCount: 0 };
      notify();
      return { detailed: callDetailed, storage: { ...callStorage } };
    },
    async pickBackupExportPath(suggestedName: string): Promise<string | null> {
      await recordOp(`pickBackupExportPath:${suggestedName}`);
      return config.backupExportPath !== undefined ? config.backupExportPath : `/tmp/${suggestedName}`;
    },
    async pickBackupImportPath(): Promise<string | null> {
      await recordOp("pickBackupImportPath");
      return config.backupImportPath !== undefined ? config.backupImportPath : "/tmp/cursor-byok-backup.json";
    },
    async exportBackup(request: BackupExportRequest): Promise<BackupExportResult> {
      await recordOp(`exportBackup:${request.path}`);
      await failOnce("advancedExportBackup");
      return {
        path: request.path,
        fileName: request.path.split("/").pop() ?? "cursor-byok-backup.json",
        encrypted: !!request.password,
        includesSecrets: request.includeSecrets,
        customProviderCount: channels.length,
        modelCount: enabledModels().length,
        keyCount: request.includeSecrets ? channelKeys.size : 0,
      };
    },
    async inspectBackup(path: string, password?: string | null): Promise<BackupInspectResult> {
      await recordOp(`inspectBackup:${path}`);
      await failOnce("advancedInspectBackup");
      return {
        status: "ready",
        fileName: path.split("/").pop() ?? "cursor-byok-backup.json",
        contentDigest: "fixture-digest",
        formatVersion: 1,
        exportedAt: "2026-12-21T00:00:00Z",
        appVersion: "3.0.0",
        encrypted: !!password,
        includesSecrets: true,
        preview: {
          customProviderCount: channels.length,
          modelCount: enabledModels().length,
          keyCount: channelKeys.size,
          sections: ["providers", "catalog", "web-tools", "image-gen", "grok-cli", "preferred-port", "ui"],
        },
      };
    },
    async importBackup(request: BackupImportRequest): Promise<BackupImportResult> {
      await recordOp(`importBackup:${request.path}`);
      await failOnce("advancedImportBackup");
      notify();
      return {
        scope: request.scope,
        mode: request.mode,
        includesSecrets: true,
        providersIncluded: true,
        customProviderCount: channels.length,
        addedProviders: 0,
        updatedProviders: channels.length,
        preservedProviders: 0,
        modelCount: enabledModels().length,
        importedClientState: {},
      };
    },
    async setDefaultContext(preset: ContextPreset): Promise<ModelsState> {
      await recordOp(`setDefaultContext:${preset}`);
      defaultContextWindow = preset;
      await Storage.setItem("fixture.defaultContextWindow", preset);
      notify();
      return currentModelsState();
    },
  };
}

const gateway: DesktopGateway = {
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
  onChange(listener: () => void, cursorState?: (state: string) => void) {
    const subscription = { listener, cursorState };
    listeners.add(subscription);
    cursorState?.(cursorAppState);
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
    const candidateModels = allModels();
    const effectiveDefault = effectiveDefaultId(candidateModels);
    const snapshotModels = candidateModels.map(row => ({
      ...testTarget(row),
      isDefault: row.enabled !== false && isChannelActive(row.channelId) && row.id === effectiveDefault,
    }));
    const data: Snapshot = {
      ...cursor,
      defaultContextWindow,
      cursorProxy: currentCursorProxy(),
      channels: channels.map(channel => {
        const active = channel.enabled !== false;
        const defaultEntry = active
          ? candidateModels.find(row => row.channelId === channel.id && row.enabled !== false && row.id === effectiveDefault)
          : undefined;
        return {
          ...channel,
          enabled: active,
          readOnly: !!channel.readOnly,
          revision: channelRevision(channel.id),
          hasEnabledGrant: channel.readOnly ? true : hasEnabledFixtureKey(channel.id),
          keys: channel.readOnly ? undefined : fixtureKeySummaries(channel.id),
          defaultModel: defaultEntry?.model ?? "",
        };
      }),
      models: snapshotModels,
      callCount: history.length ? 1234 : windowCalls.length + testCalls.length,
      traceCount: history.length ? 47 : 0,
    };
    if ((live && reads === 2) || Number(await Storage.getItem("fixture.slowSnapshot")) === reads) {
      await new Promise<void>(resolve => setTimeout(resolve, 600));
    }
    return data;
  },
  async installCaTrust(): Promise<CaTrustInstallOutcome> {
    await Storage.setItem("fixture.caInits", String(++caInits));
    if (caInstallSlowMs > 0) {
      await new Promise<void>(resolve => setTimeout(resolve, caInstallSlowMs));
    }
    await failOnce("caInit");
    if (caInstallOutcome === "trusted") {
      caState = "ready";
      caInstallCommand = null;
    } else {
      if (caState === "missing" || caState === "invalid") {
        caState = "untrusted";
      }
      caInstallCommand = caState === "untrusted" ? defaultCaCommand : null;
    }
    notify();
    return caInstallOutcome;
  },
  async diagnoseTakeover(): Promise<TakeoverDiagnostic> {
    const slowRaw = diagnoseOverride?.slowMs !== undefined
      ? diagnoseOverride.slowMs
      : Number(await Storage.getItem("fixture.slowDiagnoseTakeover") ?? 0);
    if (slowRaw && slowRaw > 0) {
      await new Promise<void>(resolve => setTimeout(resolve, slowRaw));
    }
    await failOnce("diagnoseTakeover");
    const active = cursor.cursorEnabled && caState === "ready";
    const backendAttached = await Storage.getItem("fixture.diagnoseBackendAttached") !== "no";
    const agentsWindowState: AgentsWindowPatchState = fixtureAgentsWindowState;
    const roundtripOk = active && backendAttached;
    const base: TakeoverDiagnostic = {
      proxyRunning: active,
      proxyUrl: active ? proxyUrl : null,
      settingsApplied: active,
      caState: caState ?? "missing",
      backendAttached,
      proxyRoundtripOk: roundtripOk,
      proxyRoundtripMs: roundtripOk ? 4 : null,
      proxyRoundtripError: !active
        ? "Local proxy is not running"
        : !backendAttached
          ? "Local backend is not attached"
          : null,
      observedRequests: cursor.editorInferenceObserved ? 3 : 0,
      lastObservedAtMs: cursor.editorInferenceObserved ? Date.now() - 5_000 : null,
      lastObservedPath: cursor.editorInferenceObserved ? "/aiserver.v1.InferenceService/RunInferenceSSE" : null,
      agentsWindowState,
    };
    if (!diagnoseOverride) return base;
    const { slowMs: _slowMs, ...patch } = diagnoseOverride;
    return { ...base, ...patch };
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
    return { page, total: matches.length, calls: matches.slice(start, start + query.pageSize).map(call => ({ ...call })) };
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
  async channelApiKeys(id: string): Promise<ChannelKeyDraft[]> {
    if (await Storage.getItem("fixture.slowKeyRead")) await new Promise<void>(resolve => setTimeout(resolve, 400));
    if (await Storage.getItem("fixture.keyError") === "credentials unavailable") throw new Error("credentials unavailable");
    return (channelKeys.get(id) ?? []).map(key => ({
      id: key.id,
      label: key.label,
      secret: key.secret,
      enabled: key.enabled,
      models: key.models ?? null,
    }));
  },
  async discoverChannel(draft: ChannelDraft): Promise<DiscoveredKeyGroup[]> {
    const { id, revision, baseUrl, useFullUrl, protocol } = draft;
    const index = discoveries.push(id) - 1;
    await Storage.setItem("fixture.discoveries", JSON.stringify(discoveries));
    await Storage.setItem("fixture.discoveryDraft", JSON.stringify({ id, revision, baseUrl, useFullUrl, protocol }));
    const hasSavedKey = validateDraft(draft, "discovery");
    const enteredSecret = draft.apiKey.trim() || draft.apiKeys?.find(key => key.enabled && key.secret.trim())?.secret.trim() || "";
    if (!enteredSecret && !hasSavedKey) throw new Error("channel discovery failed");
    await failOnce("discover");
    if (await Storage.getItem("fixture.discoveryFailure")) throw new Error("fixture discovery failure");
    const known = channels.find(channel => channel.id === id)?.models.map(item => item.model) ?? [];
    if (await Storage.getItem("fixture.slowDiscovery")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    const savedById = new Map((id ? channelKeys.get(id) ?? [] : []).map(key => [key.id, key]));
    const enabledKeys = (draft.apiKeys ?? []).filter(
      key => key.enabled && (key.secret.trim().length > 0 || (!!key.id && savedById.has(key.id))),
    );
    const byKeyRaw = await Storage.getItem("fixture.discoveryByKey");
    if (byKeyRaw) {
      const byKey = JSON.parse(byKeyRaw) as Record<string, DiscoveredModel[] | { error: string } | "error">;
      const targets = enabledKeys.length > 0
        ? enabledKeys
        : [{ slotId: "k-1", label: "Key 1", secret: enteredSecret, enabled: true }];
      const groups: DiscoveredKeyGroup[] = [];
      let anyOk = false;
      for (const [idx, key] of targets.entries()) {
        const resolvedSecret = key.secret.trim() || (key.id ? savedById.get(key.id)?.secret ?? "" : "");
        const spec = byKey[resolvedSecret] ?? byKey[key.label.trim()];
        if (spec === "error" || (spec && !Array.isArray(spec) && "error" in spec)) {
          groups.push({
            slotId: key.slotId || key.id || `k-${idx + 1}`,
            ...(key.id ? { keyId: key.id } : {}),
            label: key.label.trim() || `Key ${idx + 1}`,
            models: [],
            error: spec === "error" ? "fixture key discovery failure" : spec.error,
          });
        } else {
          anyOk = true;
          groups.push({
            slotId: key.slotId || key.id || `k-${idx + 1}`,
            ...(key.id ? { keyId: key.id } : {}),
            label: key.label.trim() || `Key ${idx + 1}`,
            models: Array.isArray(spec) ? spec : [],
            error: null,
          });
        }
      }
      if (!anyOk) throw new Error("fixture discovery failure");
      return groups;
    }
    const response = JSON.parse(await Storage.getItem("fixture.discoveryResponses") ?? "[]")[index];
    if (response === "error") throw new Error("fixture discovery failure");
    const modelsList: DiscoveredModel[] = response ?? Array.from(new Set([...known, "gamma-3", "delta-4"]), modelId => ({ id: modelId }));
    if (enabledKeys.length > 0) {
      return enabledKeys.map((key, idx) => ({
        slotId: key.slotId || key.id || `k-${idx + 1}`,
        ...(key.id ? { keyId: key.id } : {}),
        label: key.label.trim() || `Key ${idx + 1}`,
        models: modelsList,
        error: null,
      }));
    }
    return [{ slotId: "k-1", label: "Key 1", models: modelsList, error: null }];
  },
  async saveChannel(draft: ChannelDraft, selected: string[], declaredContexts: ModelContextHint[] = []) {
    const { id, name, baseUrl, protocol, useFullUrl } = draft;
    channelWrites.push(id);
    await Storage.setItem("fixture.channelWrites", JSON.stringify(channelWrites));
    if (await Storage.getItem("fixture.slowChannelWrite")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("save");
    if (await Storage.getItem("fixture.modelWriteFailure")) throw new Error("fixture save failure");
    const current = channels.find(channel => channel.id === id);
    const channelId = id || `channel-${channels.length + 1}`;
    validateDraft(draft, "save");
    if (draft.apiKeys && draft.apiKeys.length > 0) {
      const existingById = new Map((channelKeys.get(channelId) ?? []).map(key => [key.id, key]));
      const nextKeys: FixtureKeyRecord[] = [];
      for (const [index, key] of draft.apiKeys.entries()) {
        const existing = key.id ? existingById.get(key.id) : undefined;
        const secretRotated = key.secret.trim().length > 0 && key.secret.trim() !== existing?.secret;
        const secret = key.secret.trim() || existing?.secret || "";
        if (!secret) continue;
        const nextModels = key.models !== undefined
          ? (key.models && key.models.length > 0 ? [...new Set(key.models)] : null)
          : (secretRotated ? null : (existing?.models ?? null));
        nextKeys.push({
          id: existing?.id ?? `key-${channelId}-${nextFixtureKeyId++}`,
          label: key.label.trim() || `Key ${index + 1}`,
          secret,
          enabled: key.enabled,
          models: nextModels,
        });
      }
      if (nextKeys.length > 0) {
        channelKeys.set(channelId, nextKeys);
        await Storage.setItem("fixture.savedKeys", JSON.stringify(nextKeys.map(({ id: keyId, label, enabled, models: keyModels }) => ({
          id: keyId,
          label,
          enabled,
          models: keyModels ?? null,
        }))));
      }
    } else if (draft.apiKey.trim()) {
      const existing = channelKeys.get(channelId)?.[0];
      channelKeys.set(channelId, [{
        id: existing?.id ?? `key-${channelId}-${nextFixtureKeyId++}`,
        label: existing?.label || "Key 1",
        secret: draft.apiKey.trim(),
        enabled: true,
        models: null,
      }]);
    }
    const known = new Map(current?.models.map(item => [item.model, item.id]));
    const next = {
      id: channelId, enabled: current?.enabled ?? true, readOnly: current?.readOnly, name: name || new URL(baseUrl).host, baseUrl, protocol, useFullUrl, defaultModel: "",
      models: Array.from(new Set([...known.keys(), ...selected]), model => ({
        id: known.get(model) ?? `${channelId}-${model}`, model, selected: selected.includes(model),
      })),
    };
    channels = current ? channels.map(channel => channel.id === id ? next : channel) : [...channels, next];
    models = models.map(row => row.channelId === channelId ? { ...row, protocol, enabled: selected.includes(row.model) } : row);
    for (const model of selected) {
      if (known.has(model)) continue;
      models.push({ id: `${channelId}-${model}`, channelId, enabled: true, name: model, model, protocol, isDefault: false });
    }
    const protocolChanged = !!current && current.protocol !== protocol;
    if (protocolChanged) {
      for (const entry of next.models) declaredLimits.delete(entry.id);
    }
    const contexts = new Map<string, number>();
    for (const hint of declaredContexts) {
      const modelId = hint.model.trim();
      const tokens = hint.contextWindowTokens;
      if (!modelId || !Number.isSafeInteger(tokens) || tokens < 1 || tokens > 2_147_483_647) continue;
      contexts.set(modelId, tokens);
    }
    for (const entry of next.models) {
      if (!entry.selected) continue;
      const tokens = contexts.get(entry.model);
      if (tokens != null) declaredLimits.set(entry.id, String(tokens));
    }
    const disabledIds = new Set(next.models.filter(entry => !entry.selected).map(entry => entry.id));
    if (configuredDefault && disabledIds.has(configuredDefault)) configuredDefault = null;
    advanceRevision(channelId);
    notify();
  },
  async deleteChannel(id: string, revision: string) {
    await failOnce("deleteChannel");
    const current = channels.find(channel => channel.id === id);
    if (!current) throw new Error("channel delete failed");
    if (revision !== channelRevision(id)) throw new Error("channel stale");
    const removedIds = new Set(models.filter(model => model.channelId === id).map(model => model.id));
    channels = channels.filter(channel => channel.id !== id);
    models = models.filter(model => model.channelId !== id);
    channelKeys.delete(id);
    if (configuredDefault && removedIds.has(configuredDefault)) configuredDefault = null;
    notify();
  },
  async deleteModel(id: string, revision?: string | null) {
    await failOnce("deleteModel");
    const target = models.find(model => model.id === id);
    if (!target) throw new Error("model delete failed");
    if (target.channelId) {
      if ((revision ?? "") !== channelRevision(target.channelId)) throw new Error("channel stale");
      channels = channels.map(channel => channel.id !== target.channelId ? channel : {
        ...channel,
        models: channel.models.filter(entry => entry.id !== id),
      });
      const parent = channels.find(channel => channel.id === target.channelId);
      if (parent && parent.models.length === 0) {
        channels = channels.filter(channel => channel.id !== target.channelId);
        channelKeys.delete(target.channelId);
      } else {
        advanceRevision(target.channelId);
      }
    }
    models = models.filter(model => model.id !== id);
    if (configuredDefault === id) configuredDefault = null;
    notify();
  },
  async setChannelEnabled(id: string, revision: string, enabled: boolean) {
    await failOnce("setChannelEnabled");
    const current = channels.find(channel => channel.id === id);
    if (!current) throw new Error("channel toggle failed");
    if (revision !== channelRevision(id)) throw new Error("channel stale");
    channels = channels.map(channel => channel.id === id ? { ...channel, enabled } : channel);
    if (!enabled && configuredDefault && models.some(model => model.channelId === id && model.id === configuredDefault)) {
      configuredDefault = null;
    }
    advanceRevision(id, true);
    notify();
  },
  async setModelEnabled(id: string, revision: string | null | undefined, enabled: boolean) {
    await failOnce("setModelEnabled");
    const target = models.find(model => model.id === id);
    if (!target || !target.channelId) throw new Error("model toggle failed");
    if ((revision ?? "") !== channelRevision(target.channelId)) throw new Error("channel stale");
    channels = channels.map(channel => channel.id !== target.channelId ? channel : {
      ...channel,
      models: channel.models.map(entry => entry.id === id ? { ...entry, selected: enabled } : entry),
    });
    models = models.map(model => model.id === id ? { ...model, enabled } : model);
    if (!enabled && configuredDefault === id) configuredDefault = null;
    advanceRevision(target.channelId, true);
    notify();
  },
  async setDefaultContextWindow(preset: string) {
    if (await Storage.getItem("fixture.slowDefaultContext")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("defaultContext");
    if (await Storage.getItem("fixture.defaultContextFailure")) throw new Error("fixture default context failure");
    const normalized = preset.trim().toLowerCase();
    if (!["200k", "356k", "500k", "800k", "1m"].includes(normalized)) throw new Error("invalid default context window");
    defaultContextWindow = normalized;
    await Storage.setItem("fixture.defaultContextWindow", normalized);
  },
  async setDefault(id: string) {
    if (await Storage.getItem("fixture.modelWriteFailure")) throw new Error("fixture default failure");
    configuredDefault = id || null;
  },
  async modelPricing(id: string): Promise<ModelPricingSnapshot> {
    priceReads.push(id);
    await Storage.setItem("fixture.priceReads", JSON.stringify(priceReads));
    if (priceReads.length === 1 && await Storage.getItem("fixture.priceReadFailure")) throw new Error("PRIVATE_PRICE_ERROR");
    if (await Storage.getItem("fixture.slowPriceRead") === id) await new Promise<void>(resolve => setTimeout(resolve, 750));
    return { modelOverride: modelPrices.get(id) ?? null, inherited: { ...unknownPricing } };
  },
  async setModelPricing(id: string, value: ModelPricing) {
    priceWrites.push(id);
    await Storage.setItem("fixture.priceWrites", JSON.stringify(priceWrites));
    if (await Storage.getItem("fixture.slowPriceWrite")) await new Promise<void>(resolve => setTimeout(resolve, 750));
    if (priceWrites.length === 1 && await Storage.getItem("fixture.priceWriteFailure")) throw new Error("PRIVATE_PRICE_ERROR");
    if (value.mode === "custom") modelPrices.set(id, { ...value });
    else modelPrices.delete(id);
    await Storage.setItem("fixture.priceSaved", JSON.stringify({ id, ...value }));
  },
  async modelLimits(id: string, version: string): Promise<ModelLimits> {
    limitsReads.push({ id, version });
    await Storage.setItem("fixture.limitsReads", JSON.stringify(limitsReads));
    if (await Storage.getItem("fixture.slowLimitsRead") === id) await new Promise<void>(resolve => setTimeout(resolve, 750));
    await failOnce("limitsLoad");
    limitsTarget(id, version);
    return { ...effectiveLimits(id) };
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
    const previous = effectiveLimits(id);
    const previousDisplayName = previous.displayName ?? "";
    const trimmedDisplayName = limits.displayName !== undefined
      ? limits.displayName.replace(/\s+/g, " ").trim()
      : undefined;
    const nextDisplayName = trimmedDisplayName === undefined
      ? previousDisplayName
      : (trimmedDisplayName === row.model ? "" : trimmedDisplayName);
    const previousDefaultContext = previous.defaultContext ?? "";
    const nextDefaultContext = limits.defaultContext !== undefined
      ? limits.defaultContext.trim().toLowerCase()
      : previousDefaultContext;
    const previousDefaultEffort = previous.defaultEffort ?? "";
    const nextDefaultEffort = limits.defaultEffort !== undefined
      ? limits.defaultEffort.trim().toLowerCase()
      : previousDefaultEffort;
    const previousFast = previous.fast !== false;
    const nextFast = limits.fast !== undefined ? limits.fast : previousFast;
    const previousDefaultFast = previousFast && previous.defaultFast === true;
    const nextDefaultFast = nextFast
      ? (limits.defaultFast !== undefined ? limits.defaultFast : previousDefaultFast)
      : false;
    savedLimits.set(id, { contextWindowTokens, maxOutputTokens });
    if (nextDisplayName) savedDisplayNames.set(id, nextDisplayName);
    else savedDisplayNames.delete(id);
    if (nextDefaultContext) savedDefaultContexts.set(id, nextDefaultContext);
    else savedDefaultContexts.delete(id);
    if (nextDefaultEffort) savedDefaultEfforts.set(id, nextDefaultEffort);
    else savedDefaultEfforts.delete(id);
    if (!nextFast) savedFast.set(id, false);
    else savedFast.delete(id);
    if (nextDefaultFast) savedDefaultFast.set(id, true);
    else savedDefaultFast.delete(id);
    if (
      previousDisplayName !== nextDisplayName
      || previous.contextWindowTokens !== contextWindowTokens
      || previous.maxOutputTokens !== maxOutputTokens
      || previousDefaultContext !== nextDefaultContext
      || previousDefaultEffort !== nextDefaultEffort
      || previousFast !== nextFast
      || previousDefaultFast !== nextDefaultFast
    ) {
      advanceRevision(row.channelId);
      notify();
    }
    await Storage.setItem("fixture.limitsSaved", JSON.stringify({
      id,
      ...(nextDisplayName ? { displayName: nextDisplayName } : {}),
      contextWindowTokens,
      maxOutputTokens,
      ...(nextDefaultContext ? { defaultContext: nextDefaultContext } : {}),
      ...(nextDefaultEffort ? { defaultEffort: nextDefaultEffort } : {}),
      ...(nextFast === false ? { fast: false } : {}),
      ...(nextDefaultFast ? { defaultFast: true } : {}),
    }));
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
  async remoteSshHosts(): Promise<RemoteSshHost[]> {
    await Storage.setItem("fixture.remoteSshListReads", String(++remoteSshListReads));
    const slow = await Storage.getItem("fixture.slowRemoteSshList");
    if (slow) await new Promise<void>(resolve => setTimeout(resolve, Number(slow) || 600));
    if (nextRemoteSshListError) {
      const reason = nextRemoteSshListError;
      nextRemoteSshListError = null;
      throw new Error(reason);
    }
    await failOnce("remoteSshList");
    return remoteSshHostsList.map(item => ({ ...item }));
  },
  async configureRemoteSsh(alias: string): Promise<RemoteSshHost> {
    remoteSshOps.push(`configure:${alias}`);
    await Storage.setItem("fixture.remoteSshOps", JSON.stringify(remoteSshOps));
    const slow = await Storage.getItem("fixture.slowRemoteSsh");
    if (slow) await new Promise<void>(resolve => setTimeout(resolve, Number(slow) || 600));
    await failOnce("remoteSshConfigure");
    const portMatch = /:([1-9][0-9]{0,4})$/.exec(proxyUrl);
    const port = portMatch ? Number(portMatch[1]) : 49152;
    const index = remoteSshHostsList.findIndex(item => item.alias === alias);
    if (index < 0) throw new Error("remote ssh host not found");
    const updated: RemoteSshHost = {
      ...remoteSshHostsList[index],
      forwardedPort: port,
      status: "configured",
    };
    remoteSshHostsList[index] = updated;
    return { ...updated };
  },
  async removeRemoteSsh(alias: string): Promise<RemoteSshRemoveResult> {
    remoteSshOps.push(`remove:${alias}`);
    await Storage.setItem("fixture.remoteSshOps", JSON.stringify(remoteSshOps));
    const slow = await Storage.getItem("fixture.slowRemoteSsh");
    if (slow) await new Promise<void>(resolve => setTimeout(resolve, Number(slow) || 600));
    await failOnce("remoteSshRemove");
    const index = remoteSshHostsList.findIndex(item => item.alias === alias);
    if (index < 0) throw new Error("remote ssh host not found");
    remoteSshHostsList[index] = {
      ...remoteSshHostsList[index],
      forwardedPort: null,
      status: "unconfigured",
    };
    const localOnly = await Storage.getItem("fixture.remoteSshRemoveLocalOnly") === "yes";
    return { alias, remoteCleaned: !localOnly };
  },
  async testModel({ id, testVersion }: Snapshot["models"][number]) {
    if (testInProgress || activeTests.has(id)) throw new Error("test in progress");
    const selected = allModels().map(testTarget).find(model => model.id === id);
    if (!selected?.origin || selected.testVersion !== testVersion) {
      throw new Error("model test target changed");
    }
    if (selected.channelId && !isChannelGranted(selected.channelId)) throw new Error("model test failed");
    let cancelled = false;
    activeTests.set(id, () => { cancelled = true; });
    try {
      tests.push(id);
      const current: FixtureCall = {
        id: `test-${tests.length}`,
        conversationId: "", model: selected.model, protocol: selected.protocol, selectionReason: "test_target",
        modelId: id, route: "model_test", status: "running", sendState: "send_started", createdMs: Date.now() - 1, durationMs: -1, inputTokens: -1, outputTokens: -1, estimatedCostUsd: -1,
      };
      testCalls.unshift(current);
      await Storage.setItem("fixture.tests", JSON.stringify(tests));
      try {
        await failOnce("test");
      } catch (error) {
        Object.assign(current, { status: "error", sendState: "failed_before_send" });
        notify();
        return { callId: current.id, status: "failed", issue: error instanceof Error ? error.message : "model test failed" };
      }
      notify();
      const probeFailure = await Storage.getItem("fixture.probeDetailFailure");
      if (probeFailure) {
        return {
          callId: "",
          status: "failed",
          issue: null,
          detail: probeFailure,
          metrics: {
            durationMs: 240,
            firstValidResponseMs: null,
            outputTokens: "0",
            tokensEstimated: false,
            tokensPerSecond: null,
          },
        };
      }
      if (await Storage.getItem("fixture.failed")) {
        Object.assign(current, { status: "error", sendState: "response_received", httpStatus: 503 });
        notify();
        return { callId: current.id, status: "failed", issue: "model test failed" };
      }
      const passed = cancelled ? false : await Storage.getItem("fixture.slow") ? await new Promise<boolean>(resolve => {
        const timer = setTimeout(() => resolve(true), 2000);
        activeTests.set(id, () => {
          clearTimeout(timer);
          resolve(false);
        });
      }) : true;
      Object.assign(current, { status: passed ? "completed" : "cancelled", sendState: passed ? "response_received" : "send_started" });
      notify();
      if (!passed) return { callId: current.id, status: "cancelled" };
      const metrics: Partial<ModelTestMetrics> = JSON.parse(await Storage.getItem("fixture.testMetrics") ?? "{}");
      return {
        callId: current.id, status: "ok",
        metrics: {
          firstValidResponseMs: await Storage.getItem("fixture.missingFirstEvent") ? null : 80,
          durationMs: 1250, outputTokens: "120", tokensPerSecond: 96,
          tokensEstimated: !!await Storage.getItem("fixture.estimatedTest"),
          ...metrics,
        },
      };
    } finally {
      activeTests.delete(id);
    }
  },
  async cancelTest(modelId?: string | null) {
    const slowCancel = await Storage.getItem("fixture.slowCancelTest");
    if (slowCancel) await new Promise<void>(resolve => setTimeout(resolve, Number(slowCancel) || 400));
    await failOnce("cancelTest");
    if (modelId) {
      activeTests.get(modelId)?.();
      return;
    }
    for (const stop of [...activeTests.values()]) stop();
  },
  async setAppearance() {},
  async shutdown() {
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
  Storage.getItem("fixture.missingKey"), Storage.getItem("fixture.alphaHistory"), Storage.getItem("fixture.metricSamples"),
  Storage.getItem("fixture.metricPartial"), Storage.getItem("fixture.calls"),
  Storage.getItem("fixture.caState"),
  Storage.getItem("fixture.caInstallOutcome"),
  Storage.getItem("fixture.diagnoseAgentsWindowState"),
  Storage.getItem("fixture.remoteSshHosts"),
  Storage.getItem("fixture.updater"),
  Storage.getItem("fixture.advanced"),
  Storage.getItem("fixture.readOnlyChannel"),
  Storage.getItem("fixture.emptyChannel"),
]).then(([unset, observed, windows, changes, unsupported, appState, empty, failed, historySize, failedLog, missing, prices, unassigned, official, identifiers, orderCatalog, orderChanged, parameters, selectionReason, gitCommits, missingKey, alphaHistory, metricSamples, metricPartial, calls, initialCaState, initialCaInstallOutcome, initialDiagnoseAgentsState, initialRemoteSshHosts, initialUpdater, initialAdvanced, readOnlyChannel, emptyChannel]) => {
  if (initialCaState) {
    if (initialCaState === "__null__") {
      caState = null;
      harnessCaOverride = "ready";
      caInstallCommand = null;
    } else {
      caState = initialCaState;
      caInstallCommand = initialCaState === "untrusted" ? defaultCaCommand : null;
    }
  }
  if (
    initialCaInstallOutcome === "trusted"
    || initialCaInstallOutcome === "cancelled"
    || initialCaInstallOutcome === "unavailable"
    || initialCaInstallOutcome === "failed"
  ) {
    caInstallOutcome = initialCaInstallOutcome;
  }
  if (
    initialDiagnoseAgentsState === "notFound"
    || initialDiagnoseAgentsState === "disabled"
    || initialDiagnoseAgentsState === "enabled"
    || initialDiagnoseAgentsState === "outdated"
    || initialDiagnoseAgentsState === "overwritten"
    || initialDiagnoseAgentsState === "unreadable"
  ) {
    fixtureAgentsWindowState = initialDiagnoseAgentsState;
  }
  if (initialRemoteSshHosts) remoteSshHostsList = JSON.parse(initialRemoteSshHosts);
  if (metricSamples === "yes" || metricPartial === "yes") prepareMetricSamples(metricPartial === "yes");
  if (calls) {
    const rows: Array<Partial<FixtureCall> & Pick<CallRow, "id" | "conversationId" | "route">> = JSON.parse(calls);
    history.splice(0, history.length, ...rows.map((row, index) => ({ ...history[0], createdMs: recent - index * 1000, ...row })));
  }
  if (missingKey) {
    for (const id of missingKey.split(",")) channelKeys.delete(id.trim());
  }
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
    configuredDefault = null;
  }
  if (readOnlyChannel) {
    const ids = new Set(readOnlyChannel.split(",").map(id => id.trim()).filter(Boolean));
    channels = channels.map(channel => ids.has(channel.id) ? { ...channel, readOnly: true } : channel);
  }
  if (emptyChannel) {
    const ids = new Set(emptyChannel.split(",").map(id => id.trim()).filter(Boolean));
    const removedIds = new Set(models.filter(model => ids.has(model.channelId)).map(model => model.id));
    channels = channels.map(channel => ids.has(channel.id) ? { ...channel, models: [] } : channel);
    models = models.filter(model => !ids.has(model.channelId));
    if (configuredDefault && removedIds.has(configuredDefault)) configuredDefault = null;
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
    Storage.getItem("fixture.testChanged"), Storage.getItem("fixture.missedChange"),
  ]).then(([change, missed]) => {
    if (!change) return;
    function changeTarget(change: string) {
      testChange = change;
      if (change === "default") configuredDefault = "beta";
      if (change === "origin") channels[0] = { ...channels[0], baseUrl: "http://other.invalid:8080/private" };
      if (change === "protocol") {
        channels[0] = { ...channels[0], protocol: "openai-responses" };
        models[0] = { ...models[0], protocol: channels[0].protocol };
      }
      if (["origin", "protocol"].includes(change)) {
        channelKeys.set("north", [{ id: "key-north-1", label: "Key 1", secret: "fixture-north-key", enabled: true }]);
      }
      if (["origin", "protocol", "version"].includes(change)) advanceRevision("north");
      if (change === "removed") {
        applySelection(["alpha"], false);
        if (configuredDefault === "alpha") configuredDefault = null;
      }
      if (!missed) notify();
    }
    if (host.params.deferModelChange) host.on("changeModel", () => changeTarget(change));
    else setTimeout(() => changeTarget(change), 500);
  });
  if (unset) configuredDefault = null;
  if (observed || unsupported) {
    cursor = {
      cursorEnabled: true,
      editorInferenceObserved: observed === "editor",
      editorUnsupportedMode: unsupported === "editor",
    };
  }
  if (host.params.advanced !== false) {
    const paramConfig = typeof host.params.advanced === "object" && host.params.advanced !== null
      ? host.params.advanced as AdvancedFixtureConfig
      : {};
    const storageConfig = initialAdvanced ? JSON.parse(initialAdvanced) as AdvancedFixtureConfig : {};
    gateway.advanced = createMockAdvancedGateway({ ...paramConfig, ...storageConfig });
  }
  let updaterDriver: UpdaterDriver | undefined;
  if (initialUpdater) {
    const cfg = JSON.parse(initialUpdater) as {
      installed?: boolean;
      version?: string;
      update?: { version: string; notes?: string | null; url: string; canInstall: boolean; shell?: boolean } | null;
      checkError?: boolean;
      downloadError?: boolean;
    };
    const ops: string[] = [];
    const record = (entry: string) => {
      ops.push(entry);
      void Storage.setItem("fixture.updaterOps", JSON.stringify(ops));
    };
    updaterDriver = {
      isInstalled: () => cfg.installed ?? true,
      version: () => cfg.version ?? "2.0.4",
      async check() {
        record("check");
        if (cfg.checkError || await Storage.getItem("fixture.updaterCheckError")) throw new Error("check failed");
        const override = await Storage.getItem("fixture.updaterUpdate");
        const next = override !== null ? JSON.parse(override) : cfg.update;
        return next ? { shell: false, ...next } : null;
      },
      async download(onProgress, signal) {
        record("download");
        onProgress({ received: 5 * 1024 * 1024, total: 10 * 1024 * 1024 });
        if (await Storage.getItem("fixture.slowUpdaterDownload")) {
          await new Promise<void>((resolve, reject) => {
            const timer = setTimeout(resolve, 1000);
            signal.addEventListener("abort", () => {
              clearTimeout(timer);
              const err = new Error("aborted");
              err.name = "AbortError";
              reject(err);
            }, { once: true });
          });
        }
        if (cfg.downloadError || await Storage.getItem("fixture.updaterDownloadError")) throw new Error("download failed");
        onProgress({ received: 10 * 1024 * 1024, total: 10 * 1024 * 1024 });
      },
      async installAndRestart() {
        record("installAndRestart");
      },
      async openUrl(url: string) {
        record(`openUrl:${url}`);
      },
    };
  }
  return startDesktop(gateway, updaterDriver);
});
