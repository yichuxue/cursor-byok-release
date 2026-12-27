import {
  Backup,
  Calls,
  Desktop,
  Harness,
  ImageGen,
  Models,
  Providers,
  RemoteSsh,
  WebTools,
  type CallRecord,
  type ContextPreset,
  type CustomProviderView,
  type FetchedModelView,
  type ModelPriceView,
  type ProtocolKind,
  type ProviderModelView,
  type ProvidersSnapshot,
  type CallsSnapshot,
} from "cursor-byok/native";
import type {
  AdvancedGateway,
  CallAttempt,
  CallExportDialog,
  CallExportResult,
  CallPage,
  CallQuery,
  CallRow,
  ChannelDraft,
  ChannelRow,
  DesktopGateway,
  DiscoveredKeyGroup,
  DiscoveredModel,
  ModelContextHint,
  ModelLimits,
  ModelPricing,
  ModelPricingSnapshot,
  ModelRow,
  ModelTestReceipt,
  Snapshot,
  Usage,
  UsageBucket,
  UsageDay,
} from "./GatewayTypes";
import { callExportMetadata } from "./CallExportMetadata";
import { credentialIssue } from "../ui/GatewayError";

const POLL_INTERVAL_MS = 3_000;
const CALL_LIST_LIMIT = 1_000;
const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;
const CONTEXT_PRESETS = new Set<ContextPreset>(["200k", "356k", "500k", "800k", "1m"]);

const UNKNOWN_PRICING: ModelPricing = {
  mode: "unknown",
  inputPerMillion: "",
  outputPerMillion: "",
  cacheReadPerMillion: "",
  cacheWritePerMillion: "",
};

type ChangeListener = {
  onInvalidate: () => void;
  onCursorAppState?: (state: string) => void;
};

function formatModelId(providerId: string, modelId: string): string {
  return `custom:${providerId}/${modelId}`;
}

function parseCustomModelId(fullId: string): { providerId: string; modelId: string } {
  if (fullId.startsWith("custom:")) {
    const rest = fullId.slice("custom:".length);
    const slash = rest.indexOf("/");
    if (slash > 0 && slash < rest.length - 1) {
      return {
        providerId: rest.slice(0, slash),
        modelId: rest.slice(slash + 1),
      };
    }
  }
  throw new Error(`invalid model id: ${fullId}`);
}

function toNativeProtocol(value: string): ProtocolKind {
  switch (value.trim().toLowerCase()) {
    case "openai-chat":
    case "openai_chat":
      return "openai-chat";
    case "openai-responses":
    case "openai_responses":
      return "openai-responses";
    case "anthropic":
      return "anthropic";
    case "gemini":
      return "gemini";
    case "system-one":
    case "system_one":
      return "system-one";
    default:
      return "openai-chat";
  }
}

function toUiProtocol(value: string): string {
  switch (value.trim().toLowerCase()) {
    case "openai-chat":
    case "openai_chat":
      return "openai-chat";
    case "openai-responses":
    case "openai_responses":
      return "openai-responses";
    case "anthropic":
      return "anthropic";
    case "gemini":
      return "gemini";
    case "system-one":
    case "system_one":
      return "system-one";
    default:
      return value;
  }
}

function normalizeCaState(ca: string): string {
  const normalized = ca.trim().toLowerCase();
  if (normalized === "missing" || normalized === "untrusted" || normalized === "ready" || normalized === "invalid") {
    return normalized;
  }
  return "missing";
}

function normalizeContextPreset(preset: string): ContextPreset {
  const normalized = preset.trim().toLowerCase() as ContextPreset;
  if (CONTEXT_PRESETS.has(normalized)) return normalized;
  throw new Error(`invalid context preset: ${preset}`);
}

function stableHash(input: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x811c9dc5 ^ 0x9e3779b9;
  for (let i = 0; i < input.length; i++) {
    const ch = input.charCodeAt(i);
    h1 ^= ch;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= ch;
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  return `r_${(h1 >>> 0).toString(16).padStart(8, "0")}${(h2 >>> 0).toString(16).padStart(8, "0")}`;
}

function providerRevision(provider: CustomProviderView): string {
  return stableHash(JSON.stringify({
    id: provider.id,
    name: provider.name,
    baseUrl: provider.baseUrl,
    protocol: provider.protocol,
    enabled: provider.enabled,
    keys: provider.keys.map(key => [key.id, key.label, key.maskedSecret, key.enabled, key.models ?? null]),
    models: provider.models.map(model => [
      model.id,
      model.displayName,
      model.protocol ?? null,
      model.enabled,
      model.contextWindow ?? null,
      model.maxOutputTokens ?? null,
      model.defaultContext ?? null,
      model.defaultEffort ?? null,
      model.fast,
      model.defaultFast,
      model.price ?? null,
    ]),
  }));
}

function providerTestVersion(provider: CustomProviderView): string {
  return stableHash(JSON.stringify({
    id: provider.id,
    name: provider.name,
    baseUrl: provider.baseUrl,
    protocol: provider.protocol,
    keys: provider.keys.map(key => [key.id, key.label, key.maskedSecret, key.enabled, key.models ?? null]),
    models: provider.models.map(model => [
      model.id,
      model.displayName,
      model.protocol ?? null,
      model.contextWindow ?? null,
      model.maxOutputTokens ?? null,
      model.defaultContext ?? null,
      model.defaultEffort ?? null,
      model.fast,
      model.defaultFast,
      model.price ?? null,
    ]),
  }));
}

function callSnapshotSignature(snap: CallsSnapshot): string {
  const latest = snap.calls[0];
  let running = 0;
  for (const call of snap.calls) {
    if (call.status === "running") running++;
  }
  return [
    snap.storage.callCount,
    snap.storage.requestCount,
    snap.storage.chunkCount,
    running,
    latest?.callId ?? "",
    latest?.status ?? "",
    latest?.finishedAtMs ?? "",
    latest?.totalTokens ?? "",
  ].join("|");
}

function hostFromUrl(raw?: string | null): string | null {
  if (!raw) return null;
  const parsed = URL.parse(raw);
  return parsed?.host || null;
}

function sameHost(left?: string | null, right?: string | null): boolean {
  const a = URL.parse((left ?? "").trim());
  const b = URL.parse((right ?? "").trim());
  return !!a?.host && !!b?.host && a.protocol === b.protocol && a.host === b.host;
}

function isDecisionModel(provider: CustomProviderView, model: ProviderModelView): boolean {
  return (model.protocol ?? provider.protocol) === "system-one";
}

function effectiveTierPrice(price: ModelPriceView, promptTokens: number) {
  let active: { input: number; output: number; cacheRead: number; cacheWrite: number } = price;
  let bestAbove = -1;
  for (const tier of price.tiers ?? []) {
    if (promptTokens > tier.above && tier.above > bestAbove) {
      bestAbove = tier.above;
      active = tier;
    }
  }
  return active;
}

function providerIdFromCustomUrl(raw?: string | null): string | null {
  if (!raw || !raw.startsWith("custom://")) return null;
  const rest = raw.slice("custom://".length);
  const end = rest.indexOf("/");
  const id = end >= 0 ? rest.slice(0, end) : rest;
  return id || null;
}

interface ProviderIndex {
  byProviderId: Map<string, CustomProviderView>;
  byModelHash: Map<string, { provider: CustomProviderView; model: ProviderModelView }>;
}

function buildProviderIndex(snapshot: ProvidersSnapshot): ProviderIndex {
  const byProviderId = new Map<string, CustomProviderView>();
  const byModelHash = new Map<string, { provider: CustomProviderView; model: ProviderModelView }>();
  for (const provider of snapshot.providers) {
    byProviderId.set(provider.id, provider);
    for (const model of provider.models) {
      byModelHash.set(formatModelId(provider.id, model.id), { provider, model });
    }
  }
  return { byProviderId, byModelHash };
}

function deriveRoute(record: CallRecord): string {
  if (record.providerType === "cursor" || record.runId === "cursor-official" || record.callId.startsWith("cursor:")) {
    return "cursor_official";
  }
  if (record.callId.startsWith("auto-review-") || record.runId.startsWith("auto-review")) {
    return "agent_review";
  }
  if (record.callId.startsWith("commit-message-") || record.runId === "commit-message") {
    return "git_commit";
  }
  if (record.callId.startsWith("model-test-") || record.runId.startsWith("model-test")) {
    return "model_test";
  }
  return "cursor_inference";
}

function deriveSendState(record: CallRecord): string {
  if (
    record.responseHeadersAtMs != null
    || record.httpStatus != null
    || record.firstEventAtMs != null
    || record.firstTextAtMs != null
    || record.firstValidResponseAtMs != null
    || record.responseChunkCount > 0
    || record.responseBytes > 0
    || record.status === "completed"
  ) {
    return "response_received";
  }
  if (record.requestBytes != null || record.status === "running") {
    return "send_started";
  }
  if (record.status === "error" || record.status === "cancelled") {
    return "failed_before_send";
  }
  return "unknown";
}

function normalizeFinishReason(reason?: string | null): string | null {
  if (!reason) return null;
  switch (reason.toLowerCase()) {
    case "stop":
    case "end_turn":
      return "stop";
    case "length":
    case "max_tokens":
      return "length";
    case "tool_use":
    case "tool_calls":
      return "tool_use";
    default:
      return reason;
  }
}

function computeFreshInputTokens(record: CallRecord, protocol: string): number | null {
  if (record.inputTokens == null || record.inputTokens < 0) return null;
  const raw = record.inputTokens;
  const read = record.cacheReadTokens != null && record.cacheReadTokens >= 0 ? record.cacheReadTokens : 0;
  const write = record.cacheWriteTokens != null && record.cacheWriteTokens >= 0 ? record.cacheWriteTokens : 0;
  const hasExclusiveContext = record.contextInputTokens != null && record.contextInputTokens > raw;
  const exclusive = protocol === "anthropic" || record.requestType === "anthropic" || hasExclusiveContext || raw < read + write;
  return exclusive ? raw : Math.max(0, raw - read - write);
}

function mapCallRecordToRow(record: CallRecord, index: ProviderIndex): CallRow {
  const route = deriveRoute(record);
  const entry = record.modelHash ? index.byModelHash.get(record.modelHash) : undefined;
  const provider = entry?.provider ?? index.byProviderId.get(providerIdFromCustomUrl(record.providerUrl) ?? "");
  const model = entry?.model;
  const rawProtocol = model?.protocol ?? provider?.protocol ?? (record.requestType !== "custom" ? record.requestType : "openai-chat");
  const protocol = toUiProtocol(rawProtocol);
  const freshInputTokens = computeFreshInputTokens(record, protocol);
  const price = model?.price ?? null;
  const estimatedCostUsd = record.estimatedCostUsd != null && Number.isFinite(record.estimatedCostUsd) && record.estimatedCostUsd >= 0
    ? record.estimatedCostUsd
    : -1;
  const destination = provider?.host || hostFromUrl(provider?.baseUrl) || hostFromUrl(record.requestUrl) || record.requestUrl || null;

  return {
    id: record.callId,
    model: record.modelId || record.displayName,
    responseModelId: null,
    destination,
    protocol,
    selectionReason: null,
    reasoningEffort: record.reasoningEffort ?? null,
    fast: route === "cursor_official" ? null : record.fast,
    contextWindowTokens: model?.contextWindow ?? null,
    ttftMs: record.ttftMs ?? null,
    httpStatus: record.httpStatus ?? null,
    status: record.status,
    sendState: deriveSendState(record),
    errorMessage: record.errorMessage ?? null,
    createdMs: record.createdAtMs,
    durationMs: record.durationMs != null && record.durationMs >= 0 ? record.durationMs : -1,
    inputTokens: record.inputTokens != null && record.inputTokens >= 0 ? record.inputTokens : -1,
    freshInputTokens,
    cacheReadTokens: record.cacheReadTokens != null && record.cacheReadTokens >= 0 ? record.cacheReadTokens : null,
    cacheWriteTokens: record.cacheWriteTokens != null && record.cacheWriteTokens >= 0 ? record.cacheWriteTokens : null,
    outputTokens: record.outputTokens != null && record.outputTokens >= 0 ? record.outputTokens : -1,
    totalTokens: record.totalTokens != null && record.totalTokens >= 0 ? record.totalTokens : null,
    inputPerMillion: price ? price.input : null,
    outputPerMillion: price ? price.output : null,
    cacheReadPerMillion: price ? price.cacheRead : null,
    cacheWritePerMillion: price ? price.cacheWrite : null,
    estimatedCostUsd,
    route,
    conversationId: record.conversationId,
  };
}

function mapCallRecordToAttempt(record: CallRecord, index: ProviderIndex): CallAttempt {
  const entry = record.modelHash ? index.byModelHash.get(record.modelHash) : undefined;
  const provider = entry?.provider ?? index.byProviderId.get(providerIdFromCustomUrl(record.providerUrl) ?? "");
  const model = entry?.model;
  const rawProtocol = model?.protocol ?? provider?.protocol ?? (record.requestType !== "custom" ? record.requestType : "openai-chat");
  const protocol = toUiProtocol(rawProtocol);
  const freshInputTokens = computeFreshInputTokens(record, protocol);
  const price = model?.price ?? null;
  const destination = provider?.host || hostFromUrl(provider?.baseUrl) || hostFromUrl(record.requestUrl) || record.requestUrl || null;

  return {
    id: `${record.callId}:1`,
    number: 1,
    channelGrantId: null,
    status: record.status,
    sendState: deriveSendState(record),
    destination,
    protocol,
    modelId: record.modelId || record.displayName,
    responseModelId: null,
    maxOutputTokens: model?.maxOutputTokens ?? null,
    createdAtMs: record.createdAtMs,
    startedAtMs: record.requestStartedAtMs ?? null,
    responseAtMs: record.responseHeadersAtMs ?? null,
    firstEventAtMs: record.firstEventAtMs ?? null,
    firstTextAtMs: record.firstTextAtMs ?? null,
    finishedAtMs: record.finishedAtMs ?? null,
    durationMs: record.durationMs ?? null,
    ttfbMs: record.responseHeadersMs ?? null,
    ttftMs: record.ttftMs ?? null,
    httpStatus: record.httpStatus ?? null,
    finishReason: normalizeFinishReason(record.finishReason),
    errorKind: record.errorKind ?? null,
    inputTokens: record.inputTokens ?? null,
    freshInputTokens,
    outputTokens: record.outputTokens ?? null,
    totalTokens: record.totalTokens ?? null,
    cacheReadTokens: record.cacheReadTokens ?? null,
    cacheWriteTokens: record.cacheWriteTokens ?? null,
    reasoningTokens: record.reasoningTokens ?? null,
    inputPerMillion: price ? price.input : null,
    outputPerMillion: price ? price.output : null,
    cacheReadPerMillion: price ? price.cacheRead : null,
    cacheWritePerMillion: price ? price.cacheWrite : null,
    estimatedCostUsd: record.estimatedCostUsd ?? null,
  };
}

function hasMeasuredTokens(row: CallRow): boolean {
  return (row.totalTokens ?? -1) >= 0
    || row.outputTokens >= 0
    || row.freshInputTokens != null
    || (row.inputTokens < 0 && (row.cacheReadTokens != null || row.cacheWriteTokens != null));
}

function matchesMetric(row: CallRow, metric?: string | null): boolean {
  if (!metric) return true;
  if (row.route === "cursor_official") return metric.endsWith("_missing");
  switch (metric) {
    case "tokens":
      return hasMeasuredTokens(row);
    case "cache_hit":
      return row.freshInputTokens != null && row.cacheReadTokens != null;
    case "cost":
      return row.estimatedCostUsd >= 0;
    case "tokens_missing":
      return !matchesMetric(row, "tokens");
    case "cache_hit_missing":
      return !matchesMetric(row, "cache_hit");
    case "cost_missing":
      return !matchesMetric(row, "cost");
    default:
      return true;
  }
}

function filterCallEntries(
  records: CallRecord[],
  index: ProviderIndex,
  query: CallQuery,
): { record: CallRecord; row: CallRow }[] {
  const search = query.search.trim().toLowerCase();
  const routeSet = query.routes.length > 0 ? new Set(query.routes) : null;
  const scope = query.scope ?? null;
  const scopeModels = scope && scope.modelIds.length > 0 ? new Set(scope.modelIds) : null;
  const result: { record: CallRecord; row: CallRow }[] = [];

  for (const record of records) {
    const row = mapCallRecordToRow(record, index);
    if (query.status && query.status !== "all" && row.status !== query.status) continue;
    if (query.source) {
      const sourceMatch = query.source === "cursor_inference"
        ? row.route === "cursor_inference" || row.route === "cursor_agents_window"
        : row.route === query.source;
      if (!sourceMatch) continue;
    }
    if (!matchesMetric(row, query.metric)) continue;
    if (scope) {
      if (scope.startMs != null && row.createdMs < scope.startMs) continue;
      if (scope.endMs != null && row.createdMs >= scope.endMs) continue;
      if (scopeModels) {
        const matchedModel = (record.modelHash != null && scopeModels.has(record.modelHash))
          || scopeModels.has(row.model);
        if (!matchedModel) continue;
      }
    }
    if (search) {
      if (query.searchMode === "call_id") {
        if (row.id.toLowerCase() !== search) continue;
      } else if (query.searchMode === "session_id") {
        if (row.conversationId.toLowerCase() !== search) continue;
      } else {
        const routeHit = routeSet ? routeSet.has(row.route) : false;
        const textHit = row.id.toLowerCase().includes(search)
          || row.conversationId.toLowerCase().includes(search)
          || row.model.toLowerCase().includes(search)
          || (record.displayName?.toLowerCase().includes(search) ?? false)
          || (row.responseModelId?.toLowerCase().includes(search) ?? false)
          || (row.destination?.toLowerCase().includes(search) ?? false)
          || row.protocol.toLowerCase().includes(search)
          || row.status.toLowerCase().includes(search)
          || row.route.toLowerCase().includes(search);
        if (!routeHit && !textHit) continue;
      }
    }
    result.push({ record, row });
  }
  return result;
}

function parseOptionalPositiveInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) {
    throw new Error(`invalid integer limit: ${raw}`);
  }
  const value = Number(trimmed);
  if (!Number.isSafeInteger(value) || value < 1) {
    throw new Error(`invalid integer limit: ${raw}`);
  }
  return value;
}

function parsePriceNumber(raw: string): number {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw new Error(`invalid price: ${raw}`);
  }
  const value = Number(trimmed);
  if (!Number.isFinite(value) || value < 0) {
    throw new Error(`invalid price: ${raw}`);
  }
  return value;
}

function buildModelUpdatePayload(
  model: ProviderModelView,
  overrides: Partial<{
    displayName: string;
    contextWindow: number | null;
    maxOutputTokens: number | null;
    defaultContext: string | null;
    defaultEffort: string | null;
    fast: boolean;
    defaultFast: boolean;
    price: ModelPriceView | null;
  }>,
) {
  const fast = overrides.fast !== undefined ? overrides.fast : model.fast;
  const defaultFast = fast
    ? (overrides.defaultFast !== undefined ? overrides.defaultFast : model.defaultFast)
    : false;
  return {
    id: model.id,
    displayName: overrides.displayName !== undefined ? overrides.displayName : model.displayName,
    protocol: model.protocol ?? null,
    images: model.images,
    maxOutputTokens: overrides.maxOutputTokens !== undefined ? overrides.maxOutputTokens : (model.maxOutputTokens ?? null),
    contextWindow: overrides.contextWindow !== undefined ? overrides.contextWindow : (model.contextWindow ?? null),
    price: overrides.price !== undefined ? overrides.price : (model.price ?? null),
    efforts: model.efforts ?? null,
    defaultContext: overrides.defaultContext !== undefined ? overrides.defaultContext : (model.defaultContext ?? null),
    defaultEffort: overrides.defaultEffort !== undefined ? overrides.defaultEffort : (model.defaultEffort ?? null),
    fast,
    defaultFast,
    callIdPolicy: model.callIdPolicy,
    systemPrompt: model.systemPrompt ?? null,
    headers: model.headers,
    extraParams: model.extraParams ?? null,
  };
}

function formatExportFilename(now: Date): string {
  const pad = (value: number) => String(value).padStart(2, "0");
  const date = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}`;
  const clock = `${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`;
  return `cursor-byok-calls-${date}-${clock}.json`;
}

function abortError(): Error {
  return new DOMException("Aborted", "AbortError");
}

function extractErrorMessage(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (trimmed.startsWith("{")) {
    try {
      const parsed = JSON.parse(trimmed) as {
        error?: { message?: unknown; msg?: unknown } | string;
        message?: unknown;
        msg?: unknown;
      };
      const nested = typeof parsed.error === "object" && parsed.error !== null
        ? (parsed.error.message ?? parsed.error.msg)
        : (typeof parsed.error === "string" ? parsed.error : undefined);
      const message = nested ?? parsed.message ?? parsed.msg;
      if (typeof message === "string" && message.trim()) return message.trim();
    } catch {
      // Fall back to raw text when error body is not valid JSON.
    }
  }
  return trimmed;
}

function formatProbeDetail(status?: number | null, rawError?: string | null): string | null {
  const message = extractErrorMessage(rawError ?? "");
  if (status != null && message) {
    return message.startsWith(`HTTP ${status}`) ? message : `HTTP ${status}: ${message}`;
  }
  if (message) return message;
  return status != null ? `HTTP ${status}` : null;
}

export function createNativeGateway(): DesktopGateway {
  let harnessInst: Harness | undefined;
  let providersInst: Providers | undefined;
  let callsInst: Calls | undefined;
  let modelsInst: Models | undefined;
  let remoteSshInst: RemoteSsh | undefined;
  let webToolsInst: WebTools | undefined;
  let imageGenInst: ImageGen | undefined;
  let backupInst: Backup | undefined;
  let desktopInst: Desktop | undefined;

  const getHarness = () => (harnessInst ??= new Harness());
  const getProviders = () => (providersInst ??= new Providers());
  const getCalls = () => (callsInst ??= new Calls());
  const getModels = () => (modelsInst ??= new Models());
  const getRemoteSsh = () => (remoteSshInst ??= new RemoteSsh());
  const getWebTools = () => (webToolsInst ??= new WebTools());
  const getImageGen = () => (imageGenInst ??= new ImageGen());
  const getBackup = () => (backupInst ??= new Backup());
  const getDesktop = () => (desktopInst ??= new Desktop());

  const listeners = new Set<ChangeListener>();
  let pollTimer: number | undefined;
  let polling = false;
  let lastCallSignature: string | null = null;
  let lastHarnessSignature: string | null = null;
  let lastCaState: string | null = null;
  let lastCursorEnabled = false;
  let lastProxyUrl: string | null = null;
  let lastSettingsApplied = false;
  let lastObservedRequests = 0;
  let lastCursorAppState: string | null = null;

  const discoveredCache = new Map<string, FetchedModelView>();
  const inFlightTests = new Map<string, Set<() => void>>();
  const activeOverviews = new Map<string, () => void>();
  let exportCancelled = false;

  function harnessSignature(status: {
    integration: string;
    ca: string;
    proxyUrl?: string | null;
    settingsApplied: boolean;
    observedRequests: number;
  }): string {
    return `${status.integration}|${normalizeCaState(status.ca)}|${status.proxyUrl ?? ""}|${status.settingsApplied}|${status.observedRequests}`;
  }

  function recordHarnessPollState(status: {
    integration: string;
    ca: string;
    proxyUrl?: string | null;
    settingsApplied: boolean;
    observedRequests: number;
  }) {
    lastCaState = normalizeCaState(status.ca);
    lastCursorEnabled = status.integration === "enabled" || status.integration === "degraded";
    lastProxyUrl = status.proxyUrl ?? null;
    lastSettingsApplied = status.settingsApplied;
    lastObservedRequests = status.observedRequests;
  }

  function notifyChange() {
    for (const listener of [...listeners]) {
      listener.onInvalidate();
    }
  }

  function emitCursorAppState(state: string) {
    lastCursorAppState = state;
    for (const listener of [...listeners]) {
      listener.onCursorAppState?.(state);
    }
  }

  async function probeCursorAppState() {
    try {
      const state = await Harness.cursorAppState();
      if (listeners.size > 0) emitCursorAppState(state);
    } catch {
      if (listeners.size > 0 && lastCursorAppState === null) emitCursorAppState("unknown");
    }
  }

  async function pollOnce() {
    if (polling || listeners.size === 0) return;
    polling = true;
    try {
      const shouldPollHarness = lastCaState !== "ready" || (lastCursorEnabled && lastObservedRequests === 0);
      const [appState, callsSnap, harnessSnap] = await Promise.all([
        Harness.cursorAppState().catch(() => "unknown"),
        getCalls().snapshot().catch(() => null),
        shouldPollHarness ? getHarness().status().catch(() => null) : Promise.resolve(null),
      ]);
      if (listeners.size === 0) return;
      emitCursorAppState(appState);
      let changed = false;
      if (callsSnap) {
        const sig = callSnapshotSignature(callsSnap);
        if (lastCallSignature !== null && sig !== lastCallSignature) {
          lastCallSignature = sig;
          changed = true;
        } else if (lastCallSignature === null) {
          lastCallSignature = sig;
        }
      }
      if (harnessSnap) {
        recordHarnessPollState(harnessSnap);
        const hSig = harnessSignature(harnessSnap);
        if (lastHarnessSignature !== null && hSig !== lastHarnessSignature) {
          lastHarnessSignature = hSig;
          changed = true;
        } else if (lastHarnessSignature === null) {
          lastHarnessSignature = hSig;
        }
      }
      if (changed) notifyChange();
    } finally {
      polling = false;
    }
  }

  function startPollingIfNeeded() {
    if (pollTimer !== undefined) return;
    pollTimer = setInterval(() => {
      void pollOnce();
    }, POLL_INTERVAL_MS);
    void probeCursorAppState();
  }

  function stopPollingIfUnused() {
    if (listeners.size === 0 && pollTimer !== undefined) {
      clearInterval(pollTimer);
      pollTimer = undefined;
    }
  }

  const advanced: AdvancedGateway = {
    async snapshot() {
      const [harness, models, webTools, imageGen, callsSnap] = await Promise.all([
        getHarness().status(),
        getModels().snapshot(),
        getWebTools().snapshot(),
        getImageGen().snapshot(),
        getCalls().snapshot(),
      ]);
      return {
        harness,
        models,
        webTools,
        imageGen,
        callDetailed: callsSnap.detailed,
        callStorage: callsSnap.storage,
      };
    },
    async setPreferredPort(port) {
      const res = await getHarness().setPreferredPort(port);
      notifyChange();
      return res;
    },
    async setAgentsWindowEnabled(enabled) {
      const res = await getHarness().setAgentsWindowEnabled(enabled);
      notifyChange();
      return res;
    },
    async runAgentsWindowCommand() {
      const res = await getHarness().runAgentsWindowCommand();
      notifyChange();
      return res;
    },
    async openAppManagementSettings() {
      await getHarness().openAppManagementSettings();
    },
    async setGrokCliEnabled(enabled) {
      const res = await getHarness().setGrokCliEnabled(enabled);
      notifyChange();
      return res;
    },
    async setGrokCliSettings(settings) {
      const res = await getHarness().setGrokCliSettings(settings);
      notifyChange();
      return res;
    },
    async setHideOfficialModels(hide) {
      const res = await getModels().setHideOfficialModels(hide);
      notifyChange();
      return res;
    },
    async setAutoReviewModel(modelId) {
      const res = await getModels().setAutoReviewModel(modelId);
      notifyChange();
      return res;
    },
    async setCommitMessageModel(modelId) {
      const res = await getModels().setCommitMessageModel(modelId);
      notifyChange();
      return res;
    },
    async setAskQuestion(config) {
      const res = await getModels().setAskQuestion(config);
      notifyChange();
      return res;
    },
    async setSubagentMode(mode) {
      const res = await getModels().setSubagentMode(mode);
      notifyChange();
      return res;
    },
    async setDefaultContext(preset) {
      const res = await getModels().setDefaultContext(preset);
      notifyChange();
      return res;
    },
    async updateWebTools(patch) {
      const res = await getWebTools().update(patch);
      notifyChange();
      return res;
    },
    async updateImageGen(patch) {
      const res = await getImageGen().update(patch);
      notifyChange();
      return res;
    },
    async setCallDetailed(detailed) {
      const snap = await getCalls().setDetailed(detailed);
      lastCallSignature = callSnapshotSignature(snap);
      notifyChange();
      return { detailed: snap.detailed, storage: snap.storage };
    },
    async clearCallDetails() {
      const snap = await getCalls().clearDetails();
      lastCallSignature = callSnapshotSignature(snap);
      notifyChange();
      return { detailed: snap.detailed, storage: snap.storage };
    },
    async clearAllCalls() {
      const snap = await getCalls().clearAll();
      lastCallSignature = callSnapshotSignature(snap);
      notifyChange();
      return { detailed: snap.detailed, storage: snap.storage };
    },
    async pickBackupExportPath(suggestedName) {
      return await getBackup().pickExportPath(suggestedName);
    },
    async pickBackupImportPath() {
      return await getBackup().pickImportPath();
    },
    async exportBackup(request) {
      return await getBackup().exportBackup(request);
    },
    async inspectBackup(path, password) {
      return await getBackup().inspectBackup(path, password ?? null);
    },
    async importBackup(request) {
      const res = await getBackup().importBackup(request);
      notifyChange();
      return res;
    },
  };

  return {
    async start() {
      const [harnessState, , , callsSnap] = await Promise.all([
        getHarness().status(),
        getProviders().snapshot(),
        getModels().snapshot(),
        getCalls().snapshot(),
      ]);
      lastCallSignature = callSnapshotSignature(callsSnap);
      recordHarnessPollState(harnessState);
      lastHarnessSignature = harnessSignature(harnessState);
    },

    onChange(onInvalidate, onCursorAppState) {
      const listener: ChangeListener = { onInvalidate, onCursorAppState };
      listeners.add(listener);
      if (lastCursorAppState !== null) {
        onCursorAppState?.(lastCursorAppState);
      }
      startPollingIfNeeded();
      return () => {
        listeners.delete(listener);
        stopPollingIfUnused();
      };
    },

    async snapshot(): Promise<Snapshot> {
      const [harnessState, providersSnap, modelsState, callsSnap] = await Promise.all([
        getHarness().status(),
        getProviders().snapshot(),
        getModels().snapshot(),
        getCalls().snapshot(),
      ]);
      lastCallSignature = callSnapshotSignature(callsSnap);
      recordHarnessPollState(harnessState);
      lastHarnessSignature = harnessSignature(harnessState);

      const visibleProviders = providersSnap.providers.filter(
        provider => provider.kind !== "local-magpie" || (provider.enabled && provider.models.length > 0),
      );

      const revisions = new Map<string, string>();
      const providerEnabled = new Map<string, boolean>();
      const providerHasGrant = new Map<string, boolean>();
      const candidateModels: ModelRow[] = [];

      for (const provider of visibleProviders) {
        const revision = providerRevision(provider);
        const testVersion = providerTestVersion(provider);
        revisions.set(provider.id, revision);
        providerEnabled.set(provider.id, provider.enabled);
        providerHasGrant.set(
          provider.id,
          provider.kind === "local-magpie" ? true : provider.keys.some(key => key.enabled),
        );
        for (const model of provider.models) {
          if (isDecisionModel(provider, model)) continue;
          const id = formatModelId(provider.id, model.id);
          candidateModels.push({
            id,
            channelId: provider.id,
            enabled: model.enabled,
            name: model.displayName.trim() || model.id,
            model: model.id,
            protocol: toUiProtocol(model.protocol ?? provider.protocol),
            origin: provider.baseUrl || provider.host,
            testVersion,
            contextWindowTokens: model.contextWindow ?? null,
            isDefault: false,
          });
        }
      }

      const configuredDefault = modelsState.defaultModel ?? null;
      const activeModels = candidateModels.filter(row => row.enabled !== false && providerEnabled.get(row.channelId));
      const grantModels = activeModels.filter(row => providerHasGrant.get(row.channelId));
      const effectiveDefault = configuredDefault && grantModels.some(row => row.id === configuredDefault)
        ? configuredDefault
        : grantModels[0]?.id
          ?? (configuredDefault && activeModels.some(row => row.id === configuredDefault)
            ? configuredDefault
            : (activeModels[0]?.id ?? ""));

      const models: ModelRow[] = candidateModels.map(row => ({
        ...row,
        isDefault: row.enabled !== false && !!providerEnabled.get(row.channelId) && row.id === effectiveDefault,
      }));

      const channels: ChannelRow[] = visibleProviders.map(provider => {
        const revision = revisions.get(provider.id) ?? providerRevision(provider);
        const chatModels = provider.models.filter(model => !isDecisionModel(provider, model));
        const defaultEntry = provider.enabled
          ? chatModels.find(model => model.enabled && formatModelId(provider.id, model.id) === effectiveDefault)
          : undefined;
        return {
          id: provider.id,
          revision,
          enabled: provider.enabled,
          readOnly: provider.kind === "local-magpie",
          hasEnabledGrant: provider.kind === "local-magpie" ? true : provider.keys.some(key => key.enabled),
          keys: provider.kind === "local-magpie"
            ? undefined
            : provider.keys.map(key => ({
                id: key.id,
                label: key.label,
                maskedSecret: key.maskedSecret,
                enabled: key.enabled,
                models: key.models ?? null,
              })),
          name: provider.name,
          protocol: toUiProtocol(provider.protocol),
          baseUrl: provider.baseUrl,
          useFullUrl: false,
          models: chatModels.map(model => ({
            id: formatModelId(provider.id, model.id),
            model: model.id,
            selected: model.enabled,
          })),
          defaultModel: defaultEntry?.id ?? "",
        };
      });

      const caState = normalizeCaState(harnessState.ca);
      const cursorEnabled = harnessState.integration === "enabled" || harnessState.integration === "degraded";
      const callCount = callsSnap.storage.callCount;

      return {
        cursorEnabled,
        editorInferenceObserved: harnessState.observedRequests > 0,
        editorUnsupportedMode: false,
        defaultContextWindow: modelsState.defaultContext,
        cursorProxy: {
          caState,
          settingsApplied: harnessState.settingsApplied,
          proxyUrl: harnessState.proxyUrl ?? null,
          caInstallCommand: harnessState.caInstallCommand ?? null,
          observedRequests: harnessState.observedRequests,
          lastObservedAtMs: harnessState.lastObservedAtMs ?? null,
          lastObservedPath: harnessState.lastObservedPath ?? null,
        },
        channels,
        models,
        callCount,
        traceCount: 0,
      };
    },

    async shutdown() {
      if (pollTimer !== undefined) {
        clearInterval(pollTimer);
        pollTimer = undefined;
      }
      listeners.clear();
      if (harnessInst) {
        await harnessInst.shutdown();
      }
    },

    async installCaTrust() {
      const result = await getHarness().installCaTrust();
      recordHarnessPollState(result.harness);
      lastHarnessSignature = harnessSignature(result.harness);
      notifyChange();
      return result.outcome;
    },

    async diagnoseTakeover() {
      const diag = await getHarness().diagnose();
      const caState = normalizeCaState(diag.caState);
      const proxyUrl = diag.proxyUrl ?? null;
      if (
        caState !== lastCaState
        || proxyUrl !== lastProxyUrl
        || diag.settingsApplied !== lastSettingsApplied
        || diag.observedRequests !== lastObservedRequests
      ) {
        notifyChange();
      }
      return {
        proxyRunning: diag.proxyRunning,
        proxyUrl,
        settingsApplied: diag.settingsApplied,
        caState,
        backendAttached: diag.backendAttached,
        proxyRoundtripOk: diag.proxyRoundtripOk,
        proxyRoundtripMs: diag.proxyRoundtripMs ?? null,
        proxyRoundtripError: diag.proxyRoundtripError ?? null,
        observedRequests: diag.observedRequests,
        lastObservedAtMs: diag.lastObservedAtMs ?? null,
        lastObservedPath: diag.lastObservedPath ?? null,
        agentsWindowState: diag.agentsWindowState,
      };
    },

    async setCursorEnabled(enabled) {
      if (enabled) {
        const status = await getHarness().status();
        if (normalizeCaState(status.ca) !== "ready") {
          throw new Error("ca trust required");
        }
      }
      try {
        await getHarness().setEnabled(enabled);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error ?? "");
        if (enabled && message.toLowerCase().includes("trust the local ca")) {
          throw new Error("ca trust required");
        }
        throw error;
      }
      notifyChange();
    },

    async setDefaultContextWindow(preset) {
      await getModels().setDefaultContext(normalizeContextPreset(preset));
      notifyChange();
    },

    async setDefault(id) {
      await getModels().setDefaultModel(id || null);
      notifyChange();
    },

    async channelApiKeys(id) {
      const revealed = await getProviders().revealKeys(id);
      return revealed.map(key => ({
        id: key.id,
        label: key.label,
        secret: key.secret,
        enabled: key.enabled,
        models: key.models ?? null,
      }));
    },

    async discoverChannel(draft: ChannelDraft): Promise<DiscoveredKeyGroup[]> {
      const protocol = toNativeProtocol(draft.protocol);
      const baseUrl = draft.baseUrl.trim();
      const enabledKeys = (draft.apiKeys ?? []).filter(
        key => key.enabled && (key.secret.trim().length > 0 || (!!draft.id && !!key.id)),
      );
      const targets = enabledKeys.length > 0
        ? enabledKeys.map((key, index) => ({
            slotId: key.slotId || key.id || `key-${index + 1}`,
            ...(key.id ? { keyId: key.id } : {}),
            label: key.label.trim() || `Key ${index + 1}`,
            secret: key.secret.trim() || null,
          }))
        : draft.apiKey.trim() || draft.id
          ? [{
              slotId: "key-1",
              label: "Key 1",
              secret: draft.apiKey.trim() || null,
            }]
          : [];
      if (targets.length === 0) throw new Error("API key is required");

      const usesSavedKey = !!draft.id && targets.some(target => !target.secret);
      if (usesSavedKey) {
        const currentSnap = await getProviders().snapshot();
        const existing = currentSnap.providers.find(provider => provider.id === draft.id);
        if (!existing || (draft.revision && providerRevision(existing) !== draft.revision)) {
          throw new Error("channel stale");
        }
        if (!sameHost(existing.baseUrl, baseUrl)) {
          throw new Error("credentials unavailable");
        }
      }

      const groups = await getProviders().fetchModelsForKeys(
        draft.id || null,
        baseUrl,
        protocol,
        JSON.stringify(targets),
      );

      return groups.map((group): DiscoveredKeyGroup => {
        for (const item of group.models) {
          discoveredCache.set(`${protocol}\0${baseUrl}\0${item.id}`, item);
        }
        return {
          slotId: group.slotId,
          ...(group.keyId ? { keyId: group.keyId } : {}),
          label: group.label,
          error: group.error ? extractErrorMessage(group.error) : null,
          models: group.models.map((item): DiscoveredModel => {
            const hasAnySpec = item.contextWindow != null || item.maxOutputTokens != null || item.images;
            return {
              id: item.id,
              contextWindowTokens: item.contextWindow ?? null,
              maxInputTokens: null,
              maxOutputTokens: item.maxOutputTokens ?? null,
              imageInput: hasAnySpec ? item.images : null,
            };
          }),
        };
      });
    },

    async saveChannel(draft: ChannelDraft, selectedModels: string[], declaredContexts: ModelContextHint[]) {
      const providers = getProviders();
      const protocol = toNativeProtocol(draft.protocol);
      const baseUrl = draft.baseUrl.trim();
      const name = draft.name.trim() || hostFromUrl(baseUrl) || baseUrl;
      const enteredKey = draft.apiKey.trim();
      const syncKeyPayload = draft.apiKeys?.map((key, index) => ({
        ...(key.id ? { id: key.id } : {}),
        label: key.label.trim() || `Key ${index + 1}`,
        secret: key.secret.trim() || null,
        enabled: key.enabled,
        ...(key.models !== undefined ? { models: key.models } : {}),
      }));
      const contextByModel = new Map<string, number>();
      for (const hint of declaredContexts) {
        if (hint.contextWindowTokens > 0) {
          contextByModel.set(hint.model, hint.contextWindowTokens);
        }
      }

      const buildAddDraft = (modelId: string) => {
        const cached = discoveredCache.get(`${protocol}\0${baseUrl}\0${modelId}`);
        const contextWindow = contextByModel.get(modelId) ?? cached?.contextWindow ?? null;
        return {
          id: modelId,
          displayName: cached?.displayName?.trim() || modelId,
          images: cached?.images ?? false,
          ...(contextWindow != null && contextWindow > 0 ? { contextWindow } : {}),
          ...(cached?.maxOutputTokens != null && cached.maxOutputTokens > 0
            ? { maxOutputTokens: cached.maxOutputTokens }
            : {}),
          ...(cached?.price ? { price: cached.price } : {}),
          ...(cached?.efforts ? { efforts: cached.efforts } : {}),
          fast: cached?.fast ?? true,
        };
      };

      let mutated = false;
      try {
        if (!draft.id) {
          const hasSyncKeys = !!syncKeyPayload && syncKeyPayload.length > 0;
          const created = await providers.createProvider(
            name,
            baseUrl,
            protocol,
            !hasSyncKeys && enteredKey ? "Default" : null,
            !hasSyncKeys && enteredKey ? enteredKey : null,
          );
          mutated = true;
          try {
            if (hasSyncKeys) {
              await providers.syncKeys(created.providerId, JSON.stringify(syncKeyPayload));
            }
            if (selectedModels.length > 0) {
              const drafts = selectedModels.map(buildAddDraft);
              await providers.addModels(created.providerId, JSON.stringify(drafts));
            }
          } catch (error) {
            await providers.deleteProvider(created.providerId).catch(() => {});
            mutated = false;
            throw error;
          }
          return;
        }

        const currentSnap = await providers.snapshot();
        const existing = currentSnap.providers.find(provider => provider.id === draft.id);
        if (!existing) throw new Error("channel stale");
        if (draft.revision && providerRevision(existing) !== draft.revision) {
          throw new Error("channel stale");
        }

        await providers.updateProvider(draft.id, name, baseUrl, protocol);
        mutated = true;

        try {
          if (syncKeyPayload && syncKeyPayload.length > 0) {
            await providers.syncKeys(draft.id, JSON.stringify(syncKeyPayload));
          } else if (enteredKey) {
            const primaryKey = existing.keys.find(key => key.enabled) ?? existing.keys[0];
            if (primaryKey) {
              await providers.updateKey(draft.id, primaryKey.id, primaryKey.label || "Default", enteredKey);
              if (!primaryKey.enabled) {
                await providers.setKeyEnabled(draft.id, primaryKey.id, true);
              }
            } else {
              await providers.addKey(draft.id, "Default", enteredKey);
            }
          }
        } catch (error) {
          await providers.updateProvider(draft.id, existing.name, existing.baseUrl, existing.protocol).catch(() => {});
          mutated = false;
          throw error;
        }

        const selectedSet = new Set(selectedModels);
        const existingIds = new Set(existing.models.map(model => model.id));

        const toAdd = selectedModels.filter(modelId => !existingIds.has(modelId));
        if (toAdd.length > 0) {
          await providers.addModels(draft.id, JSON.stringify(toAdd.map(buildAddDraft)));
        }

        const toEnable = existing.models
          .filter(model => !isDecisionModel(existing, model) && !model.enabled && selectedSet.has(model.id))
          .map(model => model.id);
        if (toEnable.length > 0) {
          await providers.setModelsEnabled(draft.id, JSON.stringify(toEnable), true);
        }

        const toDisable = existing.models
          .filter(model => !isDecisionModel(existing, model) && model.enabled && !selectedSet.has(model.id))
          .map(model => model.id);
        if (toDisable.length > 0) {
          await providers.setModelsEnabled(draft.id, JSON.stringify(toDisable), false);
          const modelsState = await getModels().snapshot();
          const currentDefault = modelsState.defaultModel;
          if (currentDefault && toDisable.some(modelId => formatModelId(draft.id, modelId) === currentDefault)) {
            await getModels().setDefaultModel(null);
          }
        }
      } finally {
        if (mutated) notifyChange();
      }
    },

    async deleteChannel(id: string, revision: string) {
      const providers = getProviders();
      if (revision) {
        const currentSnap = await providers.snapshot();
        const existing = currentSnap.providers.find(provider => provider.id === id);
        if (!existing || providerRevision(existing) !== revision) {
          throw new Error("channel stale");
        }
      }
      await providers.deleteProvider(id);
      const modelsState = await getModels().snapshot();
      if (modelsState.defaultModel?.startsWith(`custom:${id}/`)) {
        await getModels().setDefaultModel(null);
      }
      notifyChange();
    },

    async deleteModel(fullId: string, revision?: string | null) {
      const { providerId, modelId } = parseCustomModelId(fullId);
      const providers = getProviders();
      if (revision) {
        const currentSnap = await providers.snapshot();
        const existing = currentSnap.providers.find(provider => provider.id === providerId);
        if (!existing || providerRevision(existing) !== revision) {
          throw new Error("channel stale");
        }
      }
      await providers.removeModel(providerId, modelId);
      const modelsState = await getModels().snapshot();
      if (modelsState.defaultModel === fullId) {
        await getModels().setDefaultModel(null);
      }
      notifyChange();
    },

    async setChannelEnabled(id: string, revision: string, enabled: boolean) {
      const providers = getProviders();
      if (revision) {
        const currentSnap = await providers.snapshot();
        const existing = currentSnap.providers.find(provider => provider.id === id);
        if (!existing || providerRevision(existing) !== revision) {
          throw new Error("channel stale");
        }
      }
      let mutated = false;
      try {
        await providers.setProviderEnabled(id, enabled);
        mutated = true;
        if (!enabled) {
          const modelsState = await getModels().snapshot();
          if (modelsState.defaultModel?.startsWith(`custom:${id}/`)) {
            await getModels().setDefaultModel(null);
          }
        }
      } finally {
        if (mutated) notifyChange();
      }
    },

    async setModelEnabled(fullId: string, revision: string | null | undefined, enabled: boolean) {
      const { providerId, modelId } = parseCustomModelId(fullId);
      const providers = getProviders();
      if (revision) {
        const currentSnap = await providers.snapshot();
        const existing = currentSnap.providers.find(provider => provider.id === providerId);
        if (!existing || providerRevision(existing) !== revision) {
          throw new Error("channel stale");
        }
      }
      let mutated = false;
      try {
        await providers.setModelEnabled(providerId, modelId, enabled);
        mutated = true;
        if (!enabled) {
          const modelsState = await getModels().snapshot();
          if (modelsState.defaultModel === fullId) {
            await getModels().setDefaultModel(null);
          }
        }
      } finally {
        if (mutated) notifyChange();
      }
    },

    async modelLimits(fullId: string, version: string): Promise<ModelLimits> {
      const { providerId, modelId } = parseCustomModelId(fullId);
      const snap = await getProviders().snapshot();
      const provider = snap.providers.find(item => item.id === providerId);
      const model = provider?.models.find(item => item.id === modelId);
      if (!provider || !model || (version && providerTestVersion(provider) !== version)) {
        throw new Error("model limits changed");
      }
      const trimmedDisplayName = model.displayName.trim();
      return {
        displayName: trimmedDisplayName && trimmedDisplayName !== model.id ? trimmedDisplayName : "",
        contextWindowTokens: model.contextWindow != null && model.contextWindow > 0 ? String(model.contextWindow) : "",
        maxOutputTokens: model.maxOutputTokens != null && model.maxOutputTokens > 0 ? String(model.maxOutputTokens) : "",
        defaultContext: model.defaultContext ?? "",
        defaultEffort: model.defaultEffort ?? "",
        supportedEfforts: model.efforts ?? null,
        fast: model.fast,
        defaultFast: model.fast && model.defaultFast,
      };
    },

    async setModelLimits(fullId: string, version: string, value: ModelLimits) {
      const { providerId, modelId } = parseCustomModelId(fullId);
      const providers = getProviders();
      const snap = await providers.snapshot();
      const provider = snap.providers.find(item => item.id === providerId);
      const model = provider?.models.find(item => item.id === modelId);
      if (!provider || !model || (version && providerTestVersion(provider) !== version)) {
        throw new Error("model limits changed");
      }
      const contextWindow = parseOptionalPositiveInt(value.contextWindowTokens);
      const maxOutputTokens = parseOptionalPositiveInt(value.maxOutputTokens);
      let displayNameOverride: string | undefined;
      if (value.displayName !== undefined) {
        const currentAlias = model.displayName.replace(/\s+/g, " ").trim();
        const normalizedCurrent = currentAlias === model.id ? "" : currentAlias;
        const nextAlias = value.displayName.replace(/\s+/g, " ").trim();
        const normalizedNext = nextAlias === model.id ? "" : nextAlias;
        if (normalizedNext !== normalizedCurrent) {
          displayNameOverride = normalizedNext;
        }
      }
      const defaultContext = value.defaultContext !== undefined
        ? (value.defaultContext.trim() || null)
        : undefined;
      const defaultEffort = value.defaultEffort !== undefined
        ? (value.defaultEffort.trim() || null)
        : undefined;
      const fast = value.fast !== undefined ? value.fast : undefined;
      const effectiveFast = fast ?? model.fast;
      const defaultFast = effectiveFast
        ? (value.defaultFast !== undefined ? value.defaultFast : undefined)
        : false;
      const update = buildModelUpdatePayload(model, {
        ...(displayNameOverride !== undefined ? { displayName: displayNameOverride } : {}),
        contextWindow,
        maxOutputTokens,
        ...(defaultContext !== undefined ? { defaultContext } : {}),
        ...(defaultEffort !== undefined ? { defaultEffort } : {}),
        ...(fast !== undefined ? { fast } : {}),
        ...(defaultFast !== undefined ? { defaultFast } : {}),
      });
      await providers.updateModels(providerId, JSON.stringify([update]));
      notifyChange();
    },

    async modelPricing(fullId: string): Promise<ModelPricingSnapshot> {
      const { providerId, modelId } = parseCustomModelId(fullId);
      const snap = await getProviders().snapshot();
      const provider = snap.providers.find(item => item.id === providerId);
      const model = provider?.models.find(item => item.id === modelId);
      if (!provider || !model) {
        throw new Error(`model not found: ${fullId}`);
      }
      const modelOverride: ModelPricing | null = model.price
        ? {
            mode: "custom",
            inputPerMillion: String(model.price.input),
            outputPerMillion: String(model.price.output),
            cacheReadPerMillion: String(model.price.cacheRead),
            cacheWritePerMillion: String(model.price.cacheWrite),
          }
        : null;
      return {
        modelOverride,
        inherited: { ...UNKNOWN_PRICING },
      };
    },

    async setModelPricing(fullId: string, value: ModelPricing) {
      const { providerId, modelId } = parseCustomModelId(fullId);
      const providers = getProviders();
      const snap = await providers.snapshot();
      const provider = snap.providers.find(item => item.id === providerId);
      const model = provider?.models.find(item => item.id === modelId);
      if (!provider || !model) {
        throw new Error(`model not found: ${fullId}`);
      }
      const nextPrice: ModelPriceView | null = value.mode === "custom"
        ? {
            input: parsePriceNumber(value.inputPerMillion),
            output: parsePriceNumber(value.outputPerMillion),
            cacheRead: parsePriceNumber(value.cacheReadPerMillion),
            cacheWrite: parsePriceNumber(value.cacheWritePerMillion),
            cacheWrite1h: model.price?.cacheWrite1h ?? null,
            tiers: model.price?.tiers ?? [],
          }
        : null;
      const update = buildModelUpdatePayload(model, { price: nextPrice });
      await providers.updateModels(providerId, JSON.stringify([update]));
      notifyChange();
    },

    async testModel(model: ModelRow): Promise<ModelTestReceipt> {
      const { providerId, modelId } = parseCustomModelId(model.id);
      let cancelled = false;
      let cancelNow!: () => void;
      const cancelledReceipt: ModelTestReceipt = {
        callId: "",
        status: "cancelled",
        issue: null,
        detail: null,
        metrics: null,
      };
      const cancelPromise = new Promise<ModelTestReceipt>(resolve => {
        cancelNow = () => {
          cancelled = true;
          resolve(cancelledReceipt);
        };
      });

      let callbacks = inFlightTests.get(model.id);
      if (!callbacks) {
        callbacks = new Set();
        inFlightTests.set(model.id, callbacks);
      }
      callbacks.add(cancelNow);

      try {
        const probePromise = getProviders().testModel(providerId, modelId).then(
          (det): ModelTestReceipt => {
            notifyChange();
            if (cancelled) return cancelledReceipt;
            return {
              callId: det.callId ?? "",
              status: det.ok ? "ok" : "failed",
              issue: null,
              detail: det.ok ? null : formatProbeDetail(det.status, det.error),
              metrics: {
                durationMs: det.ms,
                firstValidResponseMs: det.ok ? det.ms : null,
                outputTokens: "0",
                tokensEstimated: false,
                tokensPerSecond: null,
              },
            };
          },
          (error): ModelTestReceipt => {
            notifyChange();
            if (cancelled) return cancelledReceipt;
            if (credentialIssue(error)) throw error;
            const detail = extractErrorMessage(error instanceof Error ? error.message : String(error ?? ""));
            return {
              callId: "",
              status: "failed",
              issue: null,
              detail: detail || null,
              metrics: null,
            };
          },
        );
        return await Promise.race([probePromise, cancelPromise]);
      } finally {
        callbacks.delete(cancelNow);
        if (callbacks.size === 0) inFlightTests.delete(model.id);
      }
    },

    async cancelTest(modelId?: string | null) {
      if (modelId) {
        const callbacks = inFlightTests.get(modelId);
        if (callbacks) {
          for (const cancel of [...callbacks]) cancel();
        }
        await getProviders().cancelTest(modelId).catch(() => {});
        return;
      }
      for (const callbacks of [...inFlightTests.values()]) {
        for (const cancel of [...callbacks]) cancel();
      }
      await getProviders().cancelTest(null).catch(() => {});
    },

    async overview(start: number, end: number, modelIds: string[], requestId: string): Promise<Usage> {
      let aborted = false;
      let abortNow!: () => void;
      const abortPromise = new Promise<never>((_, reject) => {
        abortNow = () => {
          aborted = true;
          reject(abortError());
        };
      });
      activeOverviews.set(requestId, abortNow);
      try {
        const calls = getCalls();
        const [rangeOverview, calendarOverview, callsSnap, providersSnap] = await Promise.race([
          Promise.all([
            calls.overview(start, end, modelIds, null),
            calls.overview(null, null, modelIds, DAY_MS),
            calls.list(CALL_LIST_LIMIT),
            getProviders().snapshot(),
          ]),
          abortPromise,
        ]);
        if (aborted) throw abortError();

        const providerIndex = buildProviderIndex(providersSnap);
        const modelSet = modelIds.length > 0 ? new Set(modelIds) : null;

        const scopedCalls = callsSnap.calls.filter(call => {
          const route = deriveRoute(call);
          return (
            route !== "model_test"
            && route !== "cursor_official"
            && (!modelSet || (call.modelHash != null && modelSet.has(call.modelHash)))
          );
        });
        const inRangeEntries: { record: CallRecord; row: CallRow }[] = [];
        for (const record of scopedCalls) {
          if (record.createdAtMs < start || record.createdAtMs >= end) continue;
          inRangeEntries.push({ record, row: mapCallRecordToRow(record, providerIndex) });
        }
        const inRangeRows = inRangeEntries.map(entry => entry.row);

        const metrics = rangeOverview.metrics;
        const successful = metrics.successfulCalls;
        const failed = metrics.failedCalls;
        const cancelled = metrics.cancelledCalls;
        const interrupted = metrics.interruptedCalls;
        const running = metrics.runningCalls;
        const requests = metrics.llmCalls + running;

        let measuredCalls = 0;
        let unknownUsageCalls = 0;
        let pricedCalls = 0;
        let sampleCost = 0;
        let inputCalls = 0;
        let cacheReadCalls = 0;
        let cacheWriteCalls = 0;
        let outputCalls = 0;
        let cacheHitCalls = 0;
        let hitReadTokens = 0;
        let hitPromptTokens = 0;
        let cacheCost = 0;
        let savedCost = 0;

        for (const { record, row } of inRangeEntries) {
          if (hasMeasuredTokens(row)) measuredCalls++;
          const hasInput = row.freshInputTokens != null;
          const hasRead = row.cacheReadTokens != null;
          const hasWrite = row.cacheWriteTokens != null;
          const hasOutput = row.outputTokens >= 0;
          if (hasInput) inputCalls++;
          if (hasRead) cacheReadCalls++;
          if (hasWrite) cacheWriteCalls++;
          if (hasOutput) outputCalls++;
          if (!hasInput || !hasOutput) unknownUsageCalls++;
          if (hasInput && hasRead) {
            cacheHitCalls++;
            hitReadTokens += row.cacheReadTokens!;
            hitPromptTokens += row.freshInputTokens! + row.cacheReadTokens!;
          }
          if (row.estimatedCostUsd >= 0) {
            pricedCalls++;
            sampleCost += row.estimatedCostUsd;
            const read = row.cacheReadTokens ?? 0;
            const write = row.cacheWriteTokens ?? 0;
            const modelPrice = record.modelHash ? providerIndex.byModelHash.get(record.modelHash)?.model.price : undefined;
            const promptTotal = (row.freshInputTokens ?? 0) + read + write;
            const tier = modelPrice ? effectiveTierPrice(modelPrice, promptTotal) : null;
            const readRate = tier ? tier.cacheRead : row.cacheReadPerMillion;
            const writeRate = tier ? tier.cacheWrite : row.cacheWritePerMillion;
            const inputRate = tier ? tier.input : row.inputPerMillion;
            let rowCacheCost = 0;
            if (readRate != null && read > 0) {
              rowCacheCost += (read * readRate) / 1_000_000;
              if (inputRate != null && inputRate > readRate) {
                savedCost += (read * (inputRate - readRate)) / 1_000_000;
              }
            }
            if (writeRate != null && write > 0) {
              rowCacheCost += (write * writeRate) / 1_000_000;
            }
            cacheCost += Math.min(rowCacheCost, row.estimatedCostUsd);
          }
        }

        const beyondSample = Math.max(0, requests - inRangeRows.length);
        if (beyondSample > 0 && metrics.tokenUsage > 0) {
          measuredCalls += beyondSample;
          inputCalls += beyondSample;
          outputCalls += beyondSample;
        }
        const unknownTotalCalls = Math.max(0, requests - measuredCalls);
        const totalCost = beyondSample === 0
          ? sampleCost
          : (metrics.estimatedCostUsd ?? 0);
        const unknownCostCalls = beyondSample === 0
          ? Math.max(0, inRangeRows.length - pricedCalls)
          : (metrics.estimatedCostUsd == null ? requests : Math.max(0, inRangeRows.length - pricedCalls));

        let cacheHitRate: number | null = null;
        if (hitPromptTokens > 0) {
          cacheHitRate = hitReadTokens / hitPromptTokens;
        } else if (metrics.cacheReadTokens > 0 && metrics.inputTokens + metrics.cacheReadTokens > 0) {
          cacheHitRate = metrics.cacheReadTokens / (metrics.inputTokens + metrics.cacheReadTokens);
          cacheHitCalls = Math.max(cacheHitCalls, beyondSample || requests);
        }

        const rawSeries = rangeOverview.tokenUsageSeries;
        const bucketMs = rawSeries.length >= 2
          ? Math.max(MINUTE_MS, rawSeries[1].bucketStartMs - rawSeries[0].bucketStartMs)
          : rangeOverview.tokenUsageGranularity === "minute"
            ? MINUTE_MS
            : rangeOverview.tokenUsageGranularity === "hour"
              ? HOUR_MS
              : DAY_MS;

        interface BucketStats {
          requests: number;
          measuredCalls: number;
          unknownUsageCalls: number;
          inputCalls: number;
          cacheReadCalls: number;
          cacheWriteCalls: number;
          outputCalls: number;
        }
        const bucketMap = new Map<number, BucketStats>();
        for (const row of inRangeRows) {
          const bucketStart = Math.floor(row.createdMs / bucketMs) * bucketMs;
          let stats = bucketMap.get(bucketStart);
          if (!stats) {
            stats = {
              requests: 0,
              measuredCalls: 0,
              unknownUsageCalls: 0,
              inputCalls: 0,
              cacheReadCalls: 0,
              cacheWriteCalls: 0,
              outputCalls: 0,
            };
            bucketMap.set(bucketStart, stats);
          }
          stats.requests++;
          if (hasMeasuredTokens(row)) stats.measuredCalls++;
          const hasInput = row.freshInputTokens != null;
          const hasOutput = row.outputTokens >= 0;
          if (hasInput) stats.inputCalls++;
          if (row.cacheReadTokens != null) stats.cacheReadCalls++;
          if (row.cacheWriteTokens != null) stats.cacheWriteCalls++;
          if (hasOutput) stats.outputCalls++;
          if (!hasInput || !hasOutput) stats.unknownUsageCalls++;
        }

        const series: UsageBucket[] = rawSeries.map(bucket => {
          const totalTokens = bucket.inputTokens + bucket.cacheReadTokens + bucket.cacheWriteTokens + bucket.outputTokens;
          const stats = bucketMap.get(bucket.bucketStartMs);
          const bucketRequests = Math.max(stats?.requests ?? 0, totalTokens > 0 ? 1 : 0);
          const bucketMeasured = Math.max(stats?.measuredCalls ?? 0, totalTokens > 0 ? 1 : 0);
          return {
            startMs: bucket.bucketStartMs,
            requests: bucketRequests,
            totalTokens,
            unknownTotalCalls: Math.max(0, bucketRequests - bucketMeasured),
            measuredCalls: bucketMeasured,
            unknownUsageCalls: stats?.unknownUsageCalls ?? 0,
            inputCalls: Math.max(stats?.inputCalls ?? 0, bucket.inputTokens > 0 ? 1 : 0),
            cacheReadCalls: Math.max(stats?.cacheReadCalls ?? 0, bucket.cacheReadTokens > 0 ? 1 : 0),
            cacheWriteCalls: Math.max(stats?.cacheWriteCalls ?? 0, bucket.cacheWriteTokens > 0 ? 1 : 0),
            outputCalls: Math.max(stats?.outputCalls ?? 0, bucket.outputTokens > 0 ? 1 : 0),
            inputTokens: bucket.inputTokens,
            cachedTokens: bucket.cacheReadTokens,
            cacheWriteTokens: bucket.cacheWriteTokens,
            outputTokens: bucket.outputTokens,
          };
        });

        const dayMap = new Map<number, { measuredCalls: number; unknownTotalCalls: number }>();
        for (const record of scopedCalls) {
          const dayStart = Math.floor(record.createdAtMs / DAY_MS) * DAY_MS;
          const row = mapCallRecordToRow(record, providerIndex);
          let stats = dayMap.get(dayStart);
          if (!stats) {
            stats = { measuredCalls: 0, unknownTotalCalls: 0 };
            dayMap.set(dayStart, stats);
          }
          if (hasMeasuredTokens(row)) stats.measuredCalls++;
          else stats.unknownTotalCalls++;
        }

        const calendar: UsageDay[] = calendarOverview.tokenUsageSeries.map(bucket => {
          const totalTokens = bucket.inputTokens + bucket.cacheReadTokens + bucket.cacheWriteTokens + bucket.outputTokens;
          const stats = dayMap.get(bucket.bucketStartMs);
          return {
            startMs: bucket.bucketStartMs,
            totalTokens,
            unknownTotalCalls: stats?.unknownTotalCalls ?? 0,
            measuredCalls: Math.max(stats?.measuredCalls ?? 0, totalTokens > 0 ? 1 : 0),
          };
        });

        return {
          requests,
          successful,
          failed,
          cancelled,
          interrupted,
          running,
          totalTokens: metrics.tokenUsage,
          unknownTotalCalls,
          measuredCalls,
          unknownUsageCalls,
          unknownCostCalls,
          inputCalls,
          cacheReadCalls,
          cacheWriteCalls,
          outputCalls,
          cacheHitRate,
          cacheHitCalls,
          inputTokens: metrics.inputTokens,
          cachedTokens: metrics.cacheReadTokens,
          cacheWriteTokens: metrics.cacheWriteTokens,
          outputTokens: metrics.outputTokens,
          cost: totalCost,
          cacheCost,
          savedCost,
          granularity: rangeOverview.tokenUsageGranularity,
          series,
          calendar,
        };
      } finally {
        activeOverviews.delete(requestId);
      }
    },

    async cancelOverview(requestId: string) {
      const abort = activeOverviews.get(requestId);
      if (abort) {
        activeOverviews.delete(requestId);
        abort();
      }
    },

    async callPage(query: CallQuery): Promise<CallPage> {
      const [callsSnap, providersSnap] = await Promise.all([
        getCalls().list(CALL_LIST_LIMIT),
        getProviders().snapshot(),
      ]);
      const index = buildProviderIndex(providersSnap);
      const matched = filterCallEntries(callsSnap.calls, index, query);
      const total = matched.length;
      const pageSize = Math.max(1, query.pageSize || 20);
      const maxPage = Math.max(1, Math.ceil(total / pageSize));
      const page = Math.min(Math.max(1, query.page || 1), maxPage);
      const start = (page - 1) * pageSize;
      const calls = matched.slice(start, start + pageSize).map(entry => entry.row);
      return { page, total, calls };
    },

    async callAttempts(id: string): Promise<CallAttempt[]> {
      const [detail, providersSnap] = await Promise.all([
        getCalls().detail(id),
        getProviders().snapshot(),
      ]);
      if (!detail) return [];
      const index = buildProviderIndex(providersSnap);
      return [mapCallRecordToAttempt(detail.call, index)];
    },

    async exportCalls(query: CallQuery, _dialog: CallExportDialog): Promise<CallExportResult> {
      exportCancelled = false;
      const [callsSnap, providersSnap] = await Promise.all([
        getCalls().list(CALL_LIST_LIMIT),
        getProviders().snapshot(),
      ]);
      const index = buildProviderIndex(providersSnap);
      const matched = filterCallEntries(callsSnap.calls, index, query);
      if (exportCancelled) {
        return {
          cancelled: true,
          totalCalls: matched.length,
          exportedCalls: 0,
          exportedAttempts: 0,
          omittedAttempts: 0,
          truncated: false,
          truncationReasons: [],
          fileName: "",
        };
      }
      const payload = {
        exportedAt: new Date().toISOString(),
        totalCalls: matched.length,
        calls: matched.map(callExportMetadata),
      };
      const fileName = await getCalls().exportJson(
        formatExportFilename(new Date()),
        JSON.stringify(payload, null, 2),
      );
      if (fileName == null) {
        return {
          cancelled: true,
          totalCalls: matched.length,
          exportedCalls: 0,
          exportedAttempts: 0,
          omittedAttempts: 0,
          truncated: false,
          truncationReasons: [],
          fileName: "",
        };
      }
      return {
        cancelled: false,
        totalCalls: matched.length,
        exportedCalls: matched.length,
        exportedAttempts: matched.length,
        omittedAttempts: 0,
        truncated: false,
        truncationReasons: [],
        fileName,
      };
    },

    async cancelExport() {
      exportCancelled = true;
    },

    async remoteSshHosts() {
      const status = await getHarness().status();
      return await getRemoteSsh().listHosts(status.proxyPort ?? null);
    },

    async configureRemoteSsh(alias: string) {
      const status = await getHarness().status();
      const result = await getRemoteSsh().setupHost(alias, status.proxyPort ?? null);
      notifyChange();
      return result;
    },

    async removeRemoteSsh(alias: string) {
      const status = await getHarness().status();
      const result = await getRemoteSsh().removeHost(alias, status.proxyPort ?? null);
      notifyChange();
      return result;
    },

    async setAppearance(appearance) {
      try {
        await getDesktop().setAppearance(appearance);
      } catch {
        // Best-effort native title-bar appearance sync.
      }
    },

    advanced,
  };
}
