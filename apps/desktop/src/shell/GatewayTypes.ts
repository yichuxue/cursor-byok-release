import type {
  AgentsWindowPatchState,
  AskQuestionSettings,
  BackupExportRequest,
  BackupExportResult,
  BackupImportRequest,
  BackupImportResult,
  BackupInspectResult,
  CallStorageInfo,
  CaTrustInstallOutcome,
  ContextPreset,
  GrokCliSettings,
  HarnessState,
  ImageGenPatch,
  ImageGenState,
  ModelsState,
  SubagentMode,
  WebToolsPatch,
  WebToolsState,
} from "cursor-byok/native";

export type { CaTrustInstallOutcome };

export interface ChannelKeySummary {
  id: string;
  label: string;
  maskedSecret: string;
  enabled: boolean;
  models?: string[] | null;
}

export interface ChannelKeyDraft {
  id?: string;
  slotId?: string;
  label: string;
  secret: string;
  enabled: boolean;
  models?: string[] | null;
}

export interface ChannelDraft {
  id: string;
  revision: string;
  name: string;
  protocol: string;
  baseUrl: string;
  apiKey: string;
  apiKeys?: ChannelKeyDraft[];
  useFullUrl: boolean;
}

export interface DiscoveredModel {
  id: string;
  contextWindowTokens?: number | null;
  maxInputTokens?: number | null;
  maxOutputTokens?: number | null;
  imageInput?: boolean | null;
}

export interface DiscoveredKeyGroup {
  slotId: string;
  keyId?: string;
  label: string;
  models: DiscoveredModel[];
  error?: string | null;
}

export interface ChannelModel {
  id: string;
  model: string;
  selected: boolean;
}

export interface ChannelRow {
  id: string;
  revision: string;
  enabled?: boolean;
  readOnly?: boolean;
  hasEnabledGrant: boolean;
  keys?: ChannelKeySummary[];
  name: string;
  protocol: string;
  baseUrl: string;
  useFullUrl: boolean;
  models: ChannelModel[];
  defaultModel: string;
}

export interface ModelContextHint {
  model: string;
  contextWindowTokens: number;
}

export interface ModelRow {
  id: string;
  channelId: string;
  enabled?: boolean;
  name: string;
  model: string;
  protocol: string;
  origin: string;
  testVersion: string;
  contextWindowTokens?: number | null;
  isDefault: boolean;
}

export interface CursorProxyState {
  caState: string;
  settingsApplied: boolean;
  proxyUrl?: string | null;
  caInstallCommand?: string | null;
  observedRequests?: number;
  lastObservedAtMs?: number | null;
  lastObservedPath?: string | null;
}

export interface TakeoverDiagnostic {
  proxyRunning: boolean;
  proxyUrl?: string | null;
  settingsApplied: boolean;
  caState: string;
  backendAttached: boolean;
  proxyRoundtripOk: boolean;
  proxyRoundtripMs?: number | null;
  proxyRoundtripError?: string | null;
  observedRequests: number;
  lastObservedAtMs?: number | null;
  lastObservedPath?: string | null;
  agentsWindowState: AgentsWindowPatchState;
}

export interface Snapshot {
  cursorEnabled: boolean;
  editorInferenceObserved: boolean;
  editorUnsupportedMode: boolean;
  defaultContextWindow: string;
  cursorProxy: CursorProxyState;
  channels: ChannelRow[];
  models: ModelRow[];
  callCount: number;
  traceCount: number;
}

export interface CallScope {
  startMs?: number | null;
  endMs?: number | null;
  modelIds: string[];
}

export interface CallQuery {
  page: number;
  pageSize: number;
  status: string;
  source?: string | null;
  metric?: string | null;
  search: string;
  searchMode?: string | null;
  routes: string[];
  scope?: CallScope | null;
}

export interface CallRow {
  id: string;
  model: string;
  responseModelId?: string | null;
  destination?: string | null;
  protocol: string;
  selectionReason?: string | null;
  reasoningEffort?: string | null;
  fast?: boolean | null;
  contextWindowTokens?: number | null;
  ttftMs?: number | null;
  httpStatus?: number | null;
  status: string;
  sendState: string;
  errorMessage?: string | null;
  createdMs: number;
  durationMs: number;
  inputTokens: number;
  freshInputTokens?: number | null;
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
  outputTokens: number;
  totalTokens?: number | null;
  inputPerMillion?: number | null;
  outputPerMillion?: number | null;
  cacheReadPerMillion?: number | null;
  cacheWritePerMillion?: number | null;
  estimatedCostUsd: number;
  route: string;
  conversationId: string;
}

export interface CallPage {
  page: number;
  total: number;
  calls: CallRow[];
}

export interface CallAttempt {
  id: string;
  number: number;
  channelGrantId?: string | null;
  status: string;
  sendState: string;
  destination?: string | null;
  protocol: string;
  modelId: string;
  responseModelId?: string | null;
  maxOutputTokens?: number | null;
  createdAtMs?: number | null;
  startedAtMs?: number | null;
  responseAtMs?: number | null;
  firstEventAtMs?: number | null;
  firstTextAtMs?: number | null;
  finishedAtMs?: number | null;
  durationMs?: number | null;
  ttfbMs?: number | null;
  ttftMs?: number | null;
  httpStatus?: number | null;
  finishReason?: string | null;
  errorKind?: string | null;
  inputTokens?: number | null;
  freshInputTokens?: number | null;
  outputTokens?: number | null;
  totalTokens?: number | null;
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
  reasoningTokens?: number | null;
  inputPerMillion?: number | null;
  outputPerMillion?: number | null;
  cacheReadPerMillion?: number | null;
  cacheWritePerMillion?: number | null;
  estimatedCostUsd?: number | null;
}

export interface CallExportDialog {
  title: string;
  saveLabel: string;
}

export interface CallExportResult {
  cancelled: boolean;
  totalCalls: number;
  exportedCalls: number;
  exportedAttempts: number;
  omittedAttempts: number;
  truncated: boolean;
  truncationReasons: string[];
  fileName: string;
}

export interface ModelLimits {
  displayName?: string;
  contextWindowTokens: string;
  maxOutputTokens: string;
  defaultContext?: string;
  defaultEffort?: string;
  supportedEfforts?: string[] | null;
  fast?: boolean;
  defaultFast?: boolean;
}

export interface ModelTestMetrics {
  durationMs: number;
  firstValidResponseMs?: number | null;
  outputTokens: string;
  tokensEstimated: boolean;
  tokensPerSecond?: number | null;
}

export interface ModelTestReceipt {
  callId: string;
  status: string;
  issue?: string | null;
  detail?: string | null;
  metrics?: ModelTestMetrics | null;
}

export interface UsageBucket {
  startMs: number;
  requests: number;
  totalTokens: number;
  unknownTotalCalls: number;
  measuredCalls: number;
  unknownUsageCalls: number;
  inputCalls: number;
  cacheReadCalls: number;
  cacheWriteCalls: number;
  outputCalls: number;
  inputTokens: number;
  cachedTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
}

export interface UsageDay {
  startMs: number;
  totalTokens: number;
  unknownTotalCalls: number;
  measuredCalls: number;
}

export interface Usage {
  requests: number;
  successful: number;
  failed: number;
  cancelled: number;
  interrupted: number;
  running: number;
  totalTokens: number;
  unknownTotalCalls: number;
  measuredCalls: number;
  unknownUsageCalls: number;
  unknownCostCalls: number;
  inputCalls: number;
  cacheReadCalls: number;
  cacheWriteCalls: number;
  outputCalls: number;
  cacheHitRate?: number | null;
  cacheHitCalls: number;
  inputTokens: number;
  cachedTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  cost: number;
  cacheCost: number;
  savedCost: number;
  granularity: string;
  series: UsageBucket[];
  calendar: UsageDay[];
}

export interface ModelPricing {
  mode: string;
  inputPerMillion: string;
  outputPerMillion: string;
  cacheReadPerMillion: string;
  cacheWritePerMillion: string;
}

export interface ModelPricingSnapshot {
  modelOverride?: ModelPricing | null;
  inherited: ModelPricing;
}

export interface RemoteSshHost {
  alias: string;
  hostname?: string | null;
  forwardedPort?: number | null;
  status: string;
  cursorUsed: boolean;
}

export interface RemoteSshRemoveResult {
  alias: string;
  remoteCleaned: boolean;
}

export interface AdvancedSnapshot {
  harness: HarnessState;
  models: ModelsState;
  webTools: WebToolsState;
  imageGen: ImageGenState;
  callDetailed: boolean;
  callStorage: CallStorageInfo;
}

export interface AdvancedGateway {
  snapshot(): Promise<AdvancedSnapshot>;
  setPreferredPort(port: number | null): Promise<HarnessState>;
  setAgentsWindowEnabled(enabled: boolean): Promise<HarnessState>;
  runAgentsWindowCommand(): Promise<HarnessState>;
  openAppManagementSettings(): Promise<void>;
  setGrokCliEnabled(enabled: boolean): Promise<HarnessState>;
  setGrokCliSettings(settings: GrokCliSettings): Promise<HarnessState>;
  setHideOfficialModels(hide: boolean): Promise<ModelsState>;
  setAutoReviewModel(modelId: string | null): Promise<ModelsState>;
  setCommitMessageModel(modelId: string | null): Promise<ModelsState>;
  setAskQuestion(config: AskQuestionSettings): Promise<ModelsState>;
  setSubagentMode(mode: SubagentMode): Promise<ModelsState>;
  updateWebTools(patch: WebToolsPatch): Promise<WebToolsState>;
  updateImageGen(patch: ImageGenPatch): Promise<ImageGenState>;
  setCallDetailed(detailed: boolean): Promise<{ detailed: boolean; storage: CallStorageInfo }>;
  clearCallDetails(): Promise<{ detailed: boolean; storage: CallStorageInfo }>;
  clearAllCalls(): Promise<{ detailed: boolean; storage: CallStorageInfo }>;
  pickBackupExportPath(suggestedName: string): Promise<string | null>;
  pickBackupImportPath(): Promise<string | null>;
  exportBackup(request: BackupExportRequest): Promise<BackupExportResult>;
  inspectBackup(path: string, password?: string | null): Promise<BackupInspectResult>;
  importBackup(request: BackupImportRequest): Promise<BackupImportResult>;
  setDefaultContext?(preset: ContextPreset): Promise<ModelsState>;
}

export interface DesktopGateway {
  start(): Promise<void>;
  snapshot(): Promise<Snapshot>;
  onChange(onInvalidate: () => void, onCursorAppState?: (state: string) => void): () => void;
  shutdown(): Promise<void>;
  installCaTrust(): Promise<CaTrustInstallOutcome>;
  setCursorEnabled(enabled: boolean): Promise<void>;
  diagnoseTakeover?(): Promise<TakeoverDiagnostic>;
  remoteSshHosts(): Promise<RemoteSshHost[]>;
  configureRemoteSsh(alias: string): Promise<RemoteSshHost>;
  removeRemoteSsh(alias: string): Promise<RemoteSshRemoveResult>;
  setDefaultContextWindow(preset: string): Promise<void>;
  callPage(query: CallQuery): Promise<CallPage>;
  callAttempts(id: string): Promise<CallAttempt[]>;
  exportCalls(query: CallQuery, dialog: CallExportDialog): Promise<CallExportResult>;
  cancelExport(): Promise<void>;
  overview(start: number, end: number, models: string[], requestId: string): Promise<Usage>;
  cancelOverview(requestId: string): Promise<void>;
  channelApiKeys(id: string): Promise<ChannelKeyDraft[]>;
  discoverChannel(draft: ChannelDraft): Promise<DiscoveredKeyGroup[]>;
  saveChannel(
    draft: ChannelDraft,
    models: string[],
    declaredContexts: ModelContextHint[],
  ): Promise<void>;
  deleteChannel(id: string, revision: string): Promise<void>;
  deleteModel(id: string, revision?: string | null): Promise<void>;
  setChannelEnabled(id: string, revision: string, enabled: boolean): Promise<void>;
  setModelEnabled(id: string, revision: string | null | undefined, enabled: boolean): Promise<void>;
  modelPricing(id: string): Promise<ModelPricingSnapshot>;
  setModelPricing(id: string, value: ModelPricing): Promise<void>;
  modelLimits(id: string, version: string): Promise<ModelLimits>;
  setModelLimits(id: string, version: string, value: ModelLimits): Promise<void>;
  setDefault(id: string): Promise<void>;
  testModel(model: ModelRow): Promise<ModelTestReceipt>;
  cancelTest(modelId?: string | null): Promise<void>;
  setAppearance?(appearance: "system" | "light" | "dark"): Promise<void>;
  advanced?: AdvancedGateway;
}
