import type { CallPage, CallQuery, CallRow, CallScope, DesktopGateway, Snapshot } from "../shell/GatewayTypes";
import { cleanup, computed, effect, Image, List, resource, Scroll, signal, Text, token, View, type ViewRef } from "nsh";
import { Button, Dialog, Input, Pagination, Select, Tab, Tabs, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import downIcon from "../../assets/mdi/chevron-down.svg";
import previousIcon from "../../assets/mdi/chevron-left.svg";
import nextIcon from "../../assets/mdi/chevron-right.svg";
import searchIcon from "../../assets/mdi/search.svg";
import { scrollbar } from "../ui/Scrollbar";
import { DEFAULT_TOAST_TIMEOUT, ToastViewport, useToast } from "../ui/Toast";
import { CallAttempts } from "./CallAttempts";
import { CallExportButton, type CallExportState } from "./CallExport";
import { count, elapsed, retryAdvice, sendPhase, statusLabel, time, trimCallSearch } from "./CallFormat";
import { CallIdentifiers } from "./CallIdentifiers";
import { CallMetric, type MetricFilter } from "./CallMetric";
import { protocolLabel } from "./ModelProtocol";
import { CustomRange, formatTime, rangeModelLabels } from "./Range";
import { callCost, rate } from "./UsageFormat";

const filters = ["all", "running", "completed", "error", "cancelled", "interrupted"] as const;
const pageSizes = [20, 50, 100];
export type CallStatus = typeof filters[number];
type Options = Omit<CallQuery, "routes" | "metric" | "searchMode"> & {
  metric?: MetricFilter | null;
  searchMode?: "call_id" | "session_id";
};

export function createCallView() {
  const options = signal<Options>({ page: 1, pageSize: pageSizes[0], status: "all", source: null, search: "" });
  function select(change: Partial<Options>) {
    options.update(previous => ({ ...previous, page: 1, ...change }));
  }
  function reset(status: CallStatus = "all", scope: CallScope | null = null, filters: Partial<Pick<Options, "source" | "metric" | "searchMode">> & { search?: string } = {}) {
    select({ status, source: filters.source ?? null, metric: filters.metric, searchMode: filters.searchMode, search: filters.search ?? "", scope });
  }
  return { options, select, reset };
}

const sources: Record<string, () => string> = {
  model_test: () => t("log.modelTest"),
  git_commit: () => t("log.gitCommit"),
  agent_review: () => t("log.agentReview"),
  image_gen: () => t("log.imageGen"),
  web_search: () => t("log.webSearch"),
  cursor_agents_window: () => t("log.cursorInference"),
  cursor_inference: () => t("log.cursorInference"),
  cursor_editor: () => t("log.cursorEditor"),
  local_byok: () => "BYOK",
  cursor_official: () => "Cursor",
  external_api: () => "API",
};

const sourceChoices = Object.keys(sources).filter(route => route !== "cursor_agents_window");

function CallSearch(props: { view: ReturnType<typeof createCallView> }) {
  const { options, select } = props.view;
  const mode = () => options().searchMode;
  const field = () => {
    if (mode() === "call_id") return t("log.searchCallId");
    if (mode() === "session_id") return t("log.searchSessionId");
    return t("log.search");
  };
  function choose(value: string | null) {
    if (value !== "call_id" && value !== "session_id" && value !== "all") return;
    const searchMode = value === "all" ? undefined : value;
    if (searchMode !== mode()) select({ searchMode });
  }
  return (
    <View class="relative h-8 w-[360px] shrink-0">
      <Input
        testID="calls-search" value={options().search} placeholder={field()} accessibilityLabel={field()}
        autoComplete="off" autoCorrect={false} autoCapitalize="none" selectTextOnFocus={!!mode()}
        onChange={({ value }) => select({ search: value })}
        class={`h-8 w-full rounded-lg border border-border bg-card pl-2.5 text-[13px] text-foreground focus:border-primary ${mode() ? "pr-[128px]" : "pr-10"}`}
      />
      <View class="absolute right-0.5 top-0.5">
        <Select accessibilityLabel={t("log.searchMode")} value={mode() ?? "all"}
          items={[
            { value: "all", title: t("log.searchAll") },
            { value: "call_id", title: t("log.searchCallId") },
            { value: "session_id", title: t("log.searchSessionId") },
          ]}
          onChange={({ value }) => choose(value)} cover={false} align="end" offset={6}
          popupClass="min-w-[184px] rounded-lg border border-border bg-card p-1 shadow-md"
          itemClass="h-7 justify-center rounded-md px-2 text-xs text-foreground focus:bg-muted selected:bg-accent selected:focus:bg-accent selected:text-primary"
          trigger={
            <View testID="calls-search-mode" class="h-7 flex-row items-center gap-0.5 rounded-md px-1 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary"
              tooltip={<Tooltip class="rounded-md bg-foreground px-2 py-1"><Text class="text-xs text-background">{t("log.searchMode")}</Text></Tooltip>}>
              <If when={mode()} else={<Image src={searchIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />}>
                <Text class="px-1 text-xs font-medium text-primary">{mode() === "call_id" ? t("log.callId") : t("log.sessionId")}</Text>
              </If>
              <Image src={downIcon} class="size-3" style={{ tintColor: token("muted-foreground") }} />
            </View>
          }
        />
      </View>
    </View>
  );
}

export function CallFilters(props: { view: ReturnType<typeof createCallView> }) {
  const { options, select } = props.view;
  const label = () => {
    const source = options().source;
    return source ? sources[source]() : t("log.allSources");
  };
  return (
    <>
      <Select
        accessibilityLabel={t("log.source")}
        items={[{ value: "all", title: t("log.allSources") }, ...sourceChoices.map(value => ({ value, title: sources[value]() }))]}
        value={options().source ?? "all"}
        onChange={({ value }) => select({ source: value === "all" ? null : value })}
        cover={false} offset={4}
        popupClass="rounded-lg border border-border bg-card p-1 shadow-md"
        itemClass="h-7 justify-center rounded-md px-2 text-xs text-foreground focus:bg-muted selected:bg-accent selected:focus:bg-accent selected:text-primary"
        trigger={
          <View testID="calls-source" class="h-8 w-[168px] shrink-0 cursor-pointer flex-row items-center gap-2 rounded-lg border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{label()}</Text>
            <Image src={downIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
          </View>
        }
      />
      <CallSearch view={props.view} />
    </>
  );
}

function ScopeEditor(props: { scope?: CallScope | null; models: Snapshot["models"]; select: (scope: CallScope) => void }) {
  const open = signal(false);
  const close = () => open.set(false);
  return (
    <>
      <Button testID="calls-edit-scope" hasPopup expanded={open()} selected={!!props.scope} accessibilityLabel={t("log.editScope")}
        onPress={() => open.set(true)}
        class={`h-8 shrink-0 justify-center rounded-lg border border-border px-2.5 focus-visible:ring-2 focus-visible:ring-primary ${
          props.scope ? "bg-accent" : "bg-card hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16]"
        }`}>
        <Text class={props.scope ? "text-xs font-medium text-primary" : "text-xs font-medium text-foreground"}>{t("log.editScope")}</Text>
      </Button>
      <If when={open()}>
        <Dialog testID="calls-scope-dialog" accessibilityLabel={t("log.editScope")} accessibilityDescription={t("log.scopeHint")}
          animation="fade" backdropClass="bg-black/45" onOpenChange={close}
          class="m-auto w-[90%] max-w-[460px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
          <View class="gap-1 border-b border-border bg-muted/50 px-[18px] py-3">
            <Text role="header" class="text-sm font-semibold text-foreground">{t("log.editScope")}</Text>
            <Text class="text-xs text-muted-foreground">{t("log.scopeHint")}</Text>
          </View>
          <View class="px-[18px] py-3.5">
            <CustomRange page="calls" scope={props.scope} select={props.select} models={props.models} close={close} />
          </View>
          <ToastViewport inDialog />
        </Dialog>
      </If>
    </>
  );
}

function ScopeSummary(props: { scope: CallScope; models: Snapshot["models"]; clear: () => void }) {
  const summary = computed(() => {
    const { startMs, endMs, modelIds } = props.scope;
    const names = rangeModelLabels(props.models);
    const models = modelIds.length ? modelIds.map(id => names.get(id) ?? t("log.scopeUnavailable", { id })).join(", ") : t("log.allModels");
    if (startMs == null && endMs == null) return t("log.historySelection", { models });
    if (startMs == null || endMs == null) return t("range.invalid");
    return t("log.selection", { start: formatTime(startMs), end: formatTime(endMs), models });
  });
  return (
    <View selectable class="shrink-0 flex-row items-center gap-2 rounded-[9px] bg-muted px-3 py-1">
      <Text testID="calls-scope" accessibilityLabel={summary()} class="min-w-0 flex-1 truncate text-xs tabular-nums text-foreground" tooltip={
        <Tooltip class="max-w-[380px] rounded-lg border border-border bg-card px-2.5 py-2 shadow-sm">
          <Text class="text-xs text-foreground">{summary()}</Text>
        </Tooltip>
      }>{summary()}</Text>
      <Button testID="calls-clear-scope" style={{ userSelect: "none" }} onPress={props.clear} accessibilityLabel={t("log.clearScope")}
        class="h-6 shrink-0 cursor-pointer justify-center rounded-md px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
        <Text class="text-xs font-medium text-primary">{t("log.clearScope")}</Text>
      </Button>
    </View>
  );
}

const rowClass = "flex-row items-center gap-2 border-b border-border px-3.5";
const columns = {
  time: "w-[228px] shrink-0 truncate text-xs text-muted-foreground",
  model: "min-w-0 flex-1 truncate",
  status: "w-[116px] shrink-0",
  input: "w-28 shrink-0 truncate text-end",
  output: "w-24 shrink-0 truncate text-end",
  duration: "w-14 shrink-0 truncate text-end text-xs text-muted-foreground",
};

function CallHead() {
  return (
    <View class={`${rowClass} h-[38px] shrink-0 bg-muted`}>
      <Text class={columns.time}>{t("log.time")} · {t("log.source")}</Text>
      <Text class={`${columns.model} text-xs text-muted-foreground`}>{t("log.model")}</Text>
      <Text class={`${columns.status} truncate text-xs text-muted-foreground`}>{t("log.status")}</Text>
      <Text class={`${columns.input} text-xs text-muted-foreground`}>{t("usage.input")}</Text>
      <Text class={`${columns.output} text-xs text-muted-foreground`}>{t("usage.output")}</Text>
      <Text class={columns.duration}>{t("log.duration")}</Text>
    </View>
  );
}

function CallFields(props: { fields: { id: string; label: string; value: string; wrap?: boolean }[] }) {
  return (
    <Each of={props.fields}>
      {field => (
        <View class="flex-row items-center gap-2">
          <Text class="shrink-0 text-xs text-muted-foreground">{field().label}</Text>
          <Text testID={`call-${field().id}`} accessibilityLabel={field().value}
            class={`min-w-0 flex-1 text-end text-xs font-medium tabular-nums text-foreground ${field().wrap ? "" : "truncate"}`} tooltip={
              <Tooltip class="max-w-[360px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                <Text class="text-xs text-foreground">{field().value}</Text>
              </Tooltip>
            }>{field().value}</Text>
        </View>
      )}
    </Each>
  );
}

const reasoningEfforts = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

function contextWindow({ route, contextWindowTokens: tokens }: CallRow) {
  if (route === "cursor_official" || tokens == null || !Number.isInteger(tokens) || tokens < 1 || tokens > 2_147_483_647) return "—";
  return count(tokens);
}

function selectionReason(call: CallRow) {
  if (call.route === "cursor_official") return "—";
  switch (call.selectionReason) {
    case "run_binding": return t("log.runBinding");
    case "invocation_model":
      if (call.route === "agent_review") return t("log.reviewModel");
      return t("log.invocationModel");
    case "client_alias": return t("log.clientAlias");
    case "public_name": return t("log.publicName");
    case "test_target": return t("log.testTarget");
    case "commit_setting": return t("log.commitSetting");
    case "prepared_run": return t("log.preparedRun");
    default: return "—";
  }
}

function CallMetadata(props: { call: CallRow }) {
  const fields = computed(() => {
    const { model, responseModelId, destination, protocol, httpStatus, ttftMs, durationMs } = props.call;
    return [
      { id: "requested", label: t("log.requested"), value: model || "—" },
      { id: "selection-reason", label: t("log.selectionReason"), value: selectionReason(props.call), wrap: true },
      { id: "reported", label: t("log.reported"), value: responseModelId || "—" },
      { id: "destination", label: t("log.destination"), value: destination || "—" },
      { id: "protocol", label: t("models.protocol"), value: protocolLabel(protocol) || "—" },
      { id: "http", label: t("log.http"), value: httpStatus == null ? "—" : String(httpStatus) },
      { id: "first-text", label: t("log.firstText"), value: elapsed(ttftMs ?? -1) },
      { id: "duration", label: t("log.totalTime"), value: elapsed(durationMs) },
      { id: "total-tokens", label: t("log.recordedTotal"), value: count(props.call.totalTokens ?? -1) },
    ];
  });
  const parameters = computed(() => {
    const { reasoningEffort, fast } = props.call;
    return [
      { id: "reasoning-effort", label: t("log.reasoningEffort"), value: reasoningEffort && reasoningEfforts.includes(reasoningEffort) ? reasoningEffort : "—" },
      { id: "fast", label: t("log.fastMode"), value: fast === true ? t("log.fastMarked") : fast === false ? t("log.fastUnmarked") : "—" },
      { id: "context-window", label: t("log.contextWindow"), value: contextWindow(props.call) },
    ];
  });
  return (
    <>
      <View class="gap-0.5 border-t border-border pt-1.5">
        <CallFields fields={fields()} />
      </View>
      <View class="gap-0.5 border-t border-border pt-1.5">
        <Text testID="call-request-parameters" role="header" accessibilityLabel={t("log.requestParameters")}
          class="text-[13px] font-semibold text-foreground">{t("log.requestParameters")}</Text>
        <CallFields fields={parameters()} />
        <Text testID="call-request-parameters-hint" class="text-xs text-muted-foreground">{t("log.requestParametersHint")}</Text>
      </View>
    </>
  );
}

const rateFields = ["input", "output", "cacheRead", "cacheWrite"] as const;

function costHint(call: CallRow) {
  if (call.route === "cursor_official") return t("log.officialCost");
  if (call.estimatedCostUsd >= 0) return t("log.callPrice");
  const reasons = [];
  if (rateFields.some(field => call[`${field}PerMillion`] == null)) reasons.push(t("log.missingRates"));
  const missingInput = call.freshInputTokens == null || call.freshInputTokens < 0;
  const missingOutput = call.outputTokens < 0;
  if (missingInput && missingOutput) reasons.push(t("log.missingCostUsage"));
  else if (missingInput) reasons.push(t("log.missingCostInput"));
  else if (missingOutput) reasons.push(t("log.missingCostOutput"));
  return reasons.join(" ") || t("log.costUnavailable");
}

function CallPricing(props: { call: CallRow }) {
  const prices = computed(() => rateFields.map(field => ({
    id: `usage-${field}-price`, label: t(`pricing.${field}`), value: String(props.call[`${field}PerMillion`] ?? "—"),
  })));
  return (
    <View class="gap-1 border-t border-border px-2 pt-2">
      <If when={props.call.route !== "cursor_official"}>
        <Text testID="call-usage-rates" role="header" class="text-xs font-medium text-foreground">
          {t("log.callRates", { unit: t("pricing.unit") })}
        </Text>
        <CallFields fields={prices()} />
      </If>
      <CallFields fields={[{ id: "usage-cost", label: t("usage.cost"), value: callCost(props.call.estimatedCostUsd) }]} />
      <Text testID="call-usage-cost-hint" class="text-xs text-muted-foreground">{costHint(props.call)}</Text>
    </View>
  );
}

function CallUsage(props: { call: CallRow }) {
  const usage = computed(() => {
    const { inputTokens, outputTokens, totalTokens, freshInputTokens, cacheReadTokens, cacheWriteTokens } = props.call;
    const known = (value?: number | null): value is number => value != null && value >= 0;
    const parts = [freshInputTokens, cacheReadTokens, cacheWriteTokens, outputTokens].filter(known);
    const invalidInput = known(inputTokens) && !known(freshInputTokens);
    const partial = !known(totalTokens) && parts.length > 0 && (!known(freshInputTokens) || !known(outputTokens));
    const contribution = known(totalTokens) ? count(totalTokens)
      : parts.length ? count(parts.reduce((sum, part) => sum + part)) : "—";
    const hitRate = known(freshInputTokens) && known(cacheReadTokens) && freshInputTokens + cacheReadTokens > 0
      ? rate(cacheReadTokens, freshInputTokens + cacheReadTokens) : "—";
    const hint = known(totalTokens) ? t("log.recordedTotalHint")
      : partial ? t("log.partialTotalHint")
      : parts.length ? t("log.derivedTotalHint")
      : invalidInput ? undefined : t("usage.unreported");
    return {
      hint, invalidInput,
      totals: [
        { id: "usage-total", label: t("log.overviewTotal"), value: partial ? `${contribution}*` : contribution },
        { id: "usage-reported-total", label: t("log.recordedTotal"), value: count(totalTokens ?? -1) },
        { id: "usage-reported-input", label: t("log.reportedInput"), value: count(inputTokens) },
      ],
      breakdown: [
        { id: "usage-fresh", label: t("usage.uncached"), value: count(freshInputTokens ?? -1) },
        { id: "usage-cache-read", label: t("pricing.cacheRead"), value: count(cacheReadTokens ?? -1) },
        { id: "usage-cache-write", label: t("pricing.cacheWrite"), value: count(cacheWriteTokens ?? -1) },
        { id: "usage-output", label: t("usage.output"), value: count(outputTokens) },
        { id: "usage-hit-rate", label: t("usage.hitRate"), value: hitRate },
      ],
    };
  });
  return (
    <Scroll testID="call-usage" scrollbar={scrollbar(t("log.usage"))} class="min-h-0 flex-1" contentClass="gap-2 pr-3">
      <View selectable class="gap-2">
        <View class="gap-1 rounded-md bg-muted/50 p-2">
          <CallFields fields={usage().totals} />
        </View>
        <View class="gap-1 px-2">
          <CallFields fields={usage().breakdown} />
        </View>
        <View class="gap-1.5 border-t border-border pt-2">
          <If when={usage().hint}>{hint => <Text testID="call-usage-hint" class="text-xs text-muted-foreground">{hint()}</Text>}</If>
          <If when={usage().invalidInput}>
            <Text testID="call-usage-invalid-input" class="text-xs text-muted-foreground">{t("log.invalidInputHint")}</Text>
          </If>
          <Text testID="call-usage-cache-hint" class="text-xs text-muted-foreground">{t("log.cacheSampleHint")}</Text>
        </View>
        <CallPricing call={props.call} />
      </View>
    </Scroll>
  );
}

const detailTabs = ["details", "usage", "attempts", "identifiers"] as const;

type CallLineProps = { call: CallRow; expanded: boolean; inspect: (call: CallRow, trigger: ViewRef) => void };

export function CallDetails(props: { call: CallRow }) {
  const phase = () => {
    switch (sendPhase(props.call)) {
      case "cancelled_before_send": return t("log.cancelledBeforeSend");
      case "failed_before_send": return t("log.beforeSend");
      case "send_started": return t("log.sendStarted");
      case "response_received": return t("log.responseReceived");
      default: return t("log.unknownSend");
    }
  };
  return (
    <>
      <Text role="header" class="text-[13px] font-semibold text-foreground">{t("log.sendState")}</Text>
      <Text testID="call-send-phase" class="text-[13px] text-foreground">{phase()}</Text>
      <If when={props.call.errorMessage?.trim()}>
        {message => (
          <View selectable testID="call-error-message" class="rounded-lg border border-destructive/30 bg-destructive/5 px-2.5 py-2">
            <Text class="text-xs text-destructive">{message()}</Text>
          </View>
        )}
      </If>
      <If when={retryAdvice(props.call)}>
        {advice => <Text testID="call-send-caution" accessibilityLabel={advice()} class="text-xs text-muted-foreground">{advice()}</Text>}
      </If>
      <CallMetadata call={props.call} />
      <View class="gap-1 border-t border-border pt-2">
        <Text testID="call-estimated-cost" class="text-[13px] font-medium tabular-nums text-foreground">
          {t("usage.cost")} · {callCost(props.call.estimatedCostUsd)}
        </Text>
        <Text class="text-xs text-muted-foreground">
          {props.call.route === "cursor_official"
            ? t("log.officialCost")
            : props.call.estimatedCostUsd < 0 ? t("log.unpriced") : t("log.callPrice")}
        </Text>
      </View>
    </>
  );
}

function CallDialog(props: { call: CallRow; queryAttempts: DesktopGateway["callAttempts"]; onSession: (id: string) => void; close: () => void }) {
  const tab = signal<typeof detailTabs[number]>("details");
  return (
    <Dialog testID="call-details-dialog" backdropTestID="call-details-backdrop" accessibilityLabel={t("log.details")}
      accessibilityDescription={`${props.call.model || "—"} · ${props.call.destination || "—"} · ${statusLabel(props.call.status)}`}
      animation="fade" backdropClass="bg-black/45" onOpenChange={props.close}
      class="m-auto h-[90%] max-h-[620px] w-[90%] max-w-[580px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View testID="call-details-header" class="shrink-0 flex-row items-center gap-3 border-b border-border bg-muted/50 px-4 py-3">
        <Tabs orientation="horizontal" class="min-w-0 flex-1 flex-row gap-0.5 rounded-lg border border-border bg-card p-0.5">
          <Each of={detailTabs}>
            {item => {
              const active = () => tab() === item();
              return (
                <Tab testID={`call-tab-${item()}`} accessibilityLabel={t(`log.${item()}`)} selected={active()} onPress={() => tab.set(item())}
                  class={`group h-7 grow items-center justify-center rounded-md px-1 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary ${
                    active() ? "bg-accent" : "hover:bg-foreground/[0.06] active:bg-foreground/[0.10]"
                  }`}>
                  <Text class={`text-xs font-medium transition-colors duration-150 ${
                    active() ? "text-primary" : "text-muted-foreground group-hover:text-foreground"
                  }`}>
                    {t(`log.${item()}`)}
                  </Text>
                </Tab>
              );
            }}
          </Each>
        </Tabs>
        <Button testID="call-details-close" accessibilityLabel={t("log.close")} onPress={props.close}
          class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border bg-card px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("log.close")}</Text>
        </Button>
      </View>
      <View testID="call-details-body" class="min-h-0 flex-1 px-4 py-3">
        <If when={tab() === "details"}>
          <Scroll testID="call-details-content" scrollbar={scrollbar(t("log.details"))} class="min-h-0 flex-1" contentClass="gap-2 pr-3">
            <View selectable class="gap-2">
              <CallDetails call={props.call} />
            </View>
          </Scroll>
        </If>
        <If when={tab() === "usage"}><CallUsage call={props.call} /></If>
        <If when={tab() === "attempts"}><CallAttempts call={props.call} query={props.queryAttempts} /></If>
        <If when={tab() === "identifiers"}>
          <CallIdentifiers call={props.call} onSession={props.onSession} />
        </If>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}

function SendStatus(props: CallLineProps) {
  let trigger: ViewRef;
  const tone = () => {
    switch (props.call.status) {
      case "completed": return { badge: "border-primary/25 bg-accent", text: "text-primary" };
      case "error": return { badge: "border-destructive/25 bg-destructive/10", text: "text-destructive" };
      case "running": return { badge: "border-border bg-muted", text: "text-foreground" };
      default: return { badge: "border-border", text: "text-muted-foreground" };
    }
  };
  return (
    <Button testID={`call-status-${props.call.id}`} ref={view => { trigger = view; }} hasPopup expanded={props.expanded}
      onPress={() => props.inspect(props.call, trigger)} accessibilityLabel={t("log.showSend", {
        status: statusLabel(props.call.status), model: props.call.model || "—", host: props.call.destination || "—",
      })}
      class={`h-6 max-w-full flex-row items-center gap-0.5 rounded-full border px-1.5 hover:opacity-80 focus-visible:ring-2 focus-visible:ring-primary ${tone().badge}`}>
      <Text class={`min-w-0 shrink truncate text-xs ${tone().text}`}>{statusLabel(props.call.status)}</Text>
      <Image src={downIcon} class="size-3 shrink-0" style={{ tintColor: token("muted-foreground") }} />
    </Button>
  );
}

function callKey(row: CallRow) {
  return JSON.stringify([row.route, row.id]);
}

function CallLine(props: CallLineProps) {
  return (
    <View testID={`call-row-${callKey(props.call)}`} selectable class={`${rowClass} h-[42px] hover:bg-muted/50`}>
      <Text class={`${columns.time} tabular-nums`}>
        {time(props.call.createdMs)} · {sources[props.call.route]?.() ?? "BYOK"}
      </Text>
      <Text class={`${columns.model} text-[13px] font-medium text-foreground`} tooltip={
        <Tooltip class="max-w-[320px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
          <Text class="text-xs text-foreground">{props.call.model || "—"}</Text>
        </Tooltip>
      }>{props.call.model || "—"}</Text>
      <View style={{ userSelect: "none" }} class={`${columns.status} items-start`}>
        <SendStatus call={props.call} expanded={props.expanded} inspect={props.inspect} />
      </View>
      <Text class={`${columns.input} text-[13px] tabular-nums text-foreground`}>{count(props.call.inputTokens)}</Text>
      <Text class={`${columns.output} text-[13px] tabular-nums text-foreground`}>{count(props.call.outputTokens)}</Text>
      <Text class={`${columns.duration} tabular-nums`}>{elapsed(props.call.durationMs)}</Text>
    </View>
  );
}

function CallPager(props: { data: CallPage; size: number; disabled: boolean; select: (change: Partial<Options>) => void }) {
  const start = () => (props.data.page - 1) * props.size;
  const perPage = (size: number) => t("log.perPage", { count: String(size) });
  return (
    <View class="shrink-0 flex-row items-center gap-3 border-t border-border px-3.5 py-2">
      <Text testID="calls-range" accessibilityLiveRegion="polite" class="min-w-0 flex-1 truncate text-xs tabular-nums text-muted-foreground">
        {t("log.range", { from: count(start() + 1), to: count(start() + props.data.calls.length), total: count(props.data.total) })}
      </Text>
      <Select
        accessibilityLabel={t("log.pageSize")}
        disabled={props.disabled}
        items={pageSizes.map(size => ({ value: String(size), title: perPage(size) }))}
        value={String(props.size)}
        onChange={({ value }) => { if (value) props.select({ pageSize: Number(value) }); }}
        placement="top" cover={false} offset={4}
        popupClass="rounded-lg border border-border bg-card p-1 shadow-md"
        itemClass="h-7 justify-center rounded-md px-2 text-xs text-foreground focus:bg-muted selected:bg-accent selected:focus:bg-accent selected:text-primary"
        trigger={
          <View testID="calls-page-size" class="h-7 cursor-pointer flex-row items-center gap-2 rounded-[7px] border border-border px-2 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs tabular-nums text-foreground">{perPage(props.size)}</Text>
            <Image src={downIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
          </View>
        }
      />
      <Pagination
        testID="calls-pagination" accessibilityLabel={t("nav.calls")}
        disabled={props.disabled}
        previousAccessibilityLabel={t("log.previous")} nextAccessibilityLabel={t("log.next")}
        page={props.data.page} totalPages={Math.ceil(props.data.total / props.size)}
        onChange={({ page }) => props.select({ page })}
        class="shrink-0 flex-row items-center gap-0.5"
        itemClass="h-7 min-w-7 items-center justify-center rounded-[7px] px-1.5 hover:bg-muted selected:bg-accent selected:hover:bg-accent disabled:opacity-40 focus-visible:ring-2 focus-visible:ring-primary"
        renderItem={item => item.kind === "previous" || item.kind === "next" ? (
          <Image src={item.kind === "previous" ? previousIcon : nextIcon} class="size-4" style={{ tintColor: token("foreground") }} />
        ) : (
          <Text class={item.current ? "text-xs font-semibold tabular-nums text-primary" : "text-xs tabular-nums text-muted-foreground"}>
            {item.kind === "ellipsis" ? "…" : String(item.page)}
          </Text>
        )}
      />
    </View>
  );
}

export function Calls(props: { snapshot: () => Snapshot; query: DesktopGateway["callPage"]; queryAttempts: DesktopGateway["callAttempts"]; exporting: CallExportState; view: ReturnType<typeof createCallView> }) {
  const { options, select, reset } = props.view;
  const request = computed<CallQuery>(() => {
    if (options().searchMode) return { ...options(), routes: [] };
    const search = trimCallSearch(options().search).toLowerCase();
    const routes = search ? Object.keys(sources).filter(route => sources[route]().toLowerCase().includes(search)) : [];
    return { ...options(), search, routes };
  });
  const missingId = () => !!options().searchMode && !trimCallSearch(options().search);
  const filtered = () => !!request().scope || !!request().source || !!request().metric || request().search !== "" || request().status !== "all";
  let lastRead = props.snapshot();
  let lastSearch = request().search;
  const result = resource<CallQuery, { query: CallQuery; data: CallPage }>(() => missingId() ? undefined : request(), async (query, { signal: abort }) => {
    const typing = query.search && query.search !== lastSearch;
    lastSearch = query.search;
    if (typing) {
      await new Promise<void>(resolve => setTimeout(resolve, 150));
      abort.throwIfAborted();
    }
    lastRead = props.snapshot();
    return { query, data: await props.query(query) };
  });
  const current = () => !missingId() && result()?.query === request() ? result()?.data : undefined;
  const selection = signal<{ key: string; trigger: ViewRef }>();
  const inspect = (call: CallRow, trigger: ViewRef) => selection.set({ key: callKey(call), trigger });
  function close() {
    const trigger = selection()?.trigger;
    selection.set(undefined);
    trigger?.focus();
  }
  function showSession(id: string) {
    selection.set(undefined);
    reset("all", null, { searchMode: "session_id", search: id });
  }
  const selected = computed(() => {
    const key = selection()?.key;
    return key ? current()?.calls.find(call => callKey(call) === key) : undefined;
  });

  const toast = useToast();
  effect(() => {
    if (result.state() === "errored") {
      toast.show({
        id: "calls-load",
        testID: "calls-error",
        tone: "error",
        message: () => t("log.failed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } else {
      toast.clear("calls-load");
    }
  });
  cleanup(() => toast.clear("calls-load"));

  effect(() => {
    if (selection() && !selected()) selection.set(undefined);
  });

  effect(() => {
    if (missingId() || result.loading()) return;
    const data = current();
    if (data && data.page !== options().page) select({ page: data.page });
    else if (props.snapshot() !== lastRead) result.refetch();
  });

  return (
    <View class="min-h-0 flex-1 gap-2.5">
      <View class="shrink-0 flex-row flex-wrap items-center gap-2.5">
        <View style={{ userSelect: "none" }} class="flex-row items-center gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5">
          <Each of={filters}>
            {item => {
              const active = () => options().status === item();
              return (
                <Button
                  testID={`calls-filter-${item()}`}
                  selected={active()}
                  onPress={() => { if (!active()) select({ status: item() }); }}
                  class={`group h-6 justify-center rounded-[7px] border px-[7px] transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary ${
                    active()
                      ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
                      : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.06] active:bg-foreground/[0.10]"
                  }`}
                >
                  <Text class={`text-xs font-medium transition-colors duration-150 ${
                    active() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
                  }`}>
                    {statusLabel(item())}
                  </Text>
                </Button>
              );
            }}
          </Each>
        </View>
        <View class="flex-1" />
        <ScopeEditor scope={options().scope} models={props.snapshot().models} select={scope => select({ scope })} />
        <CallExportButton state={props.exporting} query={request} disabled={!current()} />
      </View>
      <If when={options().metric}>
        {filter => <CallMetric filter={filter()} select={metric => select({ metric })} />}
      </If>
      <If when={options().scope}>
        {scope => <ScopeSummary scope={scope()} models={props.snapshot().models} clear={() => select({ scope: null })} />}
      </If>
      <View class="min-h-0 flex-1 overflow-hidden rounded-[14px] border border-border bg-card">
        <CallHead />
        <If when={!missingId()} else={
          <View class="flex-1 items-center justify-center p-6">
            <Text testID="calls-id-required" role="text" accessibilityLiveRegion="polite" class="text-sm text-muted-foreground">
              {t(options().searchMode === "call_id" ? "log.requireCallId" : "log.requireSessionId")}
            </Text>
          </View>
        }>
          <If when={result.state() !== "errored"} else={
            <View class="flex-1 items-center justify-center gap-2">
              <Button testID="calls-retry" onPress={result.refetch} class="rounded-lg border border-border bg-card px-3 py-1.5 hover:bg-muted">
                <Text class="text-xs text-foreground">{t("nav.retry")}</Text>
              </Button>
            </View>
          }>
            <If when={current()} else={
              <View class="flex-1 items-center justify-center"><Text class="text-xs text-muted-foreground">{t("log.loading")}</Text></View>
            }>
              {data => (
                <If when={data().total > 0} else={
                  <View class="flex-1 items-center justify-center gap-3 p-6">
                    <Text class="text-sm text-muted-foreground">{filtered() ? t("log.noResults") : t("log.empty")}</Text>
                    <If when={filtered()}>
                      <Button testID="calls-reset" onPress={() => reset()}
                        class="rounded-md px-3 py-2 hover:bg-muted active:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                        <Text class="text-sm font-medium text-primary">{t("log.reset")}</Text>
                      </Button>
                    </If>
                  </View>
                }>
                  <List testID="calls-list" each={data().calls} keyExtractor={callKey} estimatedItemSize={42} class="min-h-0 flex-1">
                    {row => <CallLine call={row()} expanded={selection()?.key === callKey(row())} inspect={inspect} />}
                  </List>
                </If>
              )}
            </If>
            <If when={result()?.data.total ? result() : undefined}>
              {loaded => <CallPager data={loaded().data} size={loaded().query.pageSize} disabled={!current()} select={select} />}
            </If>
          </If>
        </If>
      </View>
      <If when={selected()}>
        {call => <CallDialog call={call()} queryAttempts={props.queryAttempts} onSession={showSession} close={close} />}
      </If>
    </View>
  );
}
