import type { Snapshot, Usage } from "cursor-byok/native";
import { cleanup, computed, effect, Image, resource, Text, token, View } from "nsh";
import { Button, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import numberFont from "../../assets/fonts/HFKos-R.ttf";
import infoIcon from "../../assets/mdi/information-outline.svg";
import { type CallStatus } from "./Calls";
import { count, statusLabel } from "./CallFormat";
import { metricLabel, type MetricKey } from "./CallMetric";
import { modelSetup } from "./ChannelAccess";
import { Heatmap, Trend } from "./Charts";
import { type ModelTesting, SetupHint } from "./ModelTest";
import { type DatedScope, type RangeFilter, rangeBounds } from "./Range";
import { compact, estimatedCost, promptUsage, rate, subtotal, totalUsage } from "./UsageFormat";

function Metric(props: { valueId?: string; label: string; hint: string; value: string; badge?: string; detail: string; highlight?: boolean }) {
  return (
    <View class="gap-1 px-4 py-2.5">
      <View class="flex-row items-center gap-1">
        <Text class="text-xs font-medium text-muted-foreground">{props.label}</Text>
        <View class="size-[15px] items-center justify-center opacity-60 hover:opacity-100" tooltip={
          <Tooltip class="max-w-[280px] rounded-lg border border-border bg-card px-2.5 py-2 shadow-sm">
            <Text class="text-xs text-foreground">{props.hint}</Text>
          </Tooltip>
        }>
          <Image src={infoIcon} class="size-[13px]" style={{ tintColor: token("muted-foreground") }} />
        </View>
      </View>
      <View class="flex-row items-center gap-1">
        <Text testID={props.valueId} style={{ fontFamily: numberFont }} adjustsFontSizeToFit minimumFontScale={0.75}
          class={`min-w-0 flex-1 truncate text-[24px] font-semibold leading-[27px] ${props.highlight ? "text-primary" : "text-foreground"}`}>
          {props.value}
        </Text>
        <If when={props.badge}>
          <Text adjustsFontSizeToFit minimumFontScale={0.85}
            class={`max-w-[68%] shrink-0 truncate text-end text-[11px] ${props.highlight ? "text-primary" : "text-muted-foreground"}`}>{props.badge}</Text>
        </If>
      </View>
      <Text adjustsFontSizeToFit minimumFontScale={0.9} class="truncate text-xs text-muted-foreground">{props.detail}</Text>
    </View>
  );
}

function Metrics(props: { usage: Usage; onCalls: (status: CallStatus, metric?: MetricKey) => void }) {
  const calls = () => props.usage.requests;
  const openLabel = (metric: MetricKey, included: number) => t("usage.openMetric", {
    metric: metricLabel(metric), included: count(included), total: count(calls()),
  });
  const hits = computed(() => {
    const { cacheHitRate, cacheHitCalls, requests } = props.usage;
    if (cacheHitRate == null) return { value: requests ? "—" : "--", badge: "" };
    const value = rate(cacheHitRate, 1);
    if (cacheHitCalls < requests) return { value: `${value}*`, badge: `${count(cacheHitCalls)}/${count(requests)}` };
    return { value, badge: cacheHitRate >= 0.5 ? t("usage.high") : t("usage.normal") };
  });
  const decided = () => props.usage.successful + props.usage.failed;
  const cost = (amount: number) => estimatedCost(amount, props.usage.unknownCostCalls, calls());
  const costDetail = () => props.usage.unknownCostCalls > 0
    ? t("usage.unpriced", { count: count(props.usage.unknownCostCalls) })
    : props.usage.savedCost > 0 ? t("usage.saving", { value: cost(props.usage.savedCost) }) : t("usage.pricing");
  const others = () => t("usage.otherResults", {
    cancelled: compact(props.usage.cancelled), interrupted: compact(props.usage.interrupted), running: compact(props.usage.running),
  });
  return (
    <View testID="overview-metrics" class="shrink-0 flex-row border-b border-border">
      <Button testID="overview-metric-tokens" accessibilityLabel={openLabel("tokens", props.usage.measuredCalls)}
        accessibilityDescription={totalUsage(props.usage, count)} onPress={() => props.onCalls("all", "tokens")}
        class="min-w-0 flex-1 hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-primary">
        <Metric valueId="overview-total" label={t("usage.tokens")} hint={t("usage.tokenHint")} value={totalUsage(props.usage)}
          badge={t("usage.generated", { value: subtotal(props.usage.outputTokens, props.usage.outputCalls, calls()) })}
          detail={t("usage.prompt", { value: promptUsage(props.usage) })} />
      </Button>
      <Button testID="overview-metric-cache_hit" accessibilityLabel={openLabel("cache_hit", props.usage.cacheHitCalls)}
        accessibilityDescription={hits().value} onPress={() => props.onCalls("all", "cache_hit")}
        class="min-w-0 flex-1 border-l border-border hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-primary">
        <Metric label={t("usage.hitRate")} hint={t("usage.hitHint", { known: count(props.usage.cacheHitCalls), total: count(calls()) })}
          value={hits().value} badge={hits().badge} highlight={props.usage.cacheHitRate != null}
          detail={t("usage.read", { value: subtotal(props.usage.cachedTokens, props.usage.cacheReadCalls, calls()) })} />
      </Button>
      <Button testID="overview-view-calls" accessibilityLabel={t("usage.viewAll")} onPress={() => props.onCalls("all")}
        class="min-w-0 flex-1 border-l border-border hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-primary">
        <Metric label={t("usage.requests")} hint={`${others()}\n${t("usage.callHint")}`} value={compact(calls())}
          badge={decided() ? t("usage.successRate", { value: rate(props.usage.successful, decided()) }) : ""}
          detail={t("usage.results", { success: compact(props.usage.successful), failed: compact(props.usage.failed) })} />
      </Button>
      <Button testID="overview-metric-cost" accessibilityLabel={openLabel("cost", calls() - props.usage.unknownCostCalls)}
        accessibilityDescription={cost(props.usage.cost)} onPress={() => props.onCalls("all", "cost")}
        class="min-w-0 flex-1 border-l border-border hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-primary">
        <Metric label={t("usage.cost")} hint={t("usage.costHint")} value={cost(props.usage.cost)}
          badge={t("usage.cacheCost", { value: cost(props.usage.cacheCost) })}
          detail={costDetail()} />
      </Button>
    </View>
  );
}

function CallLinks(props: { usage: Usage; onCalls: (status: CallStatus) => void }) {
  const breakdown = computed(() => [
    { status: "completed", value: props.usage.successful },
    { status: "error", value: props.usage.failed },
    { status: "running", value: props.usage.running },
    { status: "cancelled", value: props.usage.cancelled },
    { status: "interrupted", value: props.usage.interrupted },
  ] as const);
  return (
    <If when={props.usage.requests > 0}>
      <View class="shrink-0 flex-row flex-wrap items-center gap-1 px-3 pt-1.5">
        <Text class="px-1 text-xs text-muted-foreground">{t("usage.history")}</Text>
        <Each of={breakdown().filter(item => item.value > 0)}>
          {item => (
            <Button testID={`overview-calls-${item().status}`} onPress={() => props.onCalls(item().status)}
              accessibilityLabel={t("usage.openStatus", { status: statusLabel(item().status, "group"), count: count(item().value) })}
              class="h-6 flex-row items-center gap-1.5 rounded-md px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs text-muted-foreground">{statusLabel(item().status, "group")}</Text>
              <Text class={`text-xs font-semibold tabular-nums ${item().status === "error" ? "text-destructive" : "text-primary"}`}>{compact(item().value)}</Text>
            </Button>
          )}
        </Each>
      </View>
    </If>
  );
}

function FirstUse(props: { data: Snapshot; disabled: boolean; start: () => void }) {
  const setup = computed(() => modelSetup(props.data));
  const step = () => setup().step;
  const action = () => {
    const current = setup();
    if (current.step === "add") return t("channels.create");
    if (current.step === "test") return t("setup.testAction");
    return current.step === "key" && current.channel ? t("channels.edit") : t("setup.enableAction");
  };
  return (
    <View testID="overview-setup" class="min-h-0 flex-1 items-center justify-center gap-3 px-5">
      <Text role="header" class="text-center text-base font-semibold text-foreground">{t(`setup.${step()}`)}</Text>
      <Text class="max-w-[520px] text-center text-[13px] text-muted-foreground">{t(`setup.${step()}Hint`)}</Text>
      <Button testID="overview-setup-action" disabled={props.disabled} onPress={props.start}
        class="h-8 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
        <Text class="text-[13px] font-semibold text-primary-foreground">{action()}</Text>
      </Button>
      <Text class="max-w-[520px] text-center text-xs text-muted-foreground">{t("setup.scope")}</Text>
    </View>
  );
}

function Composition(props: { usage: Usage }) {
  const parts = computed(() => [
    { label: t("usage.uncached"), color: token("chart-input"), value: props.usage.inputTokens, known: props.usage.inputCalls },
    { label: t("usage.cached"), color: token("chart-read"), value: props.usage.cachedTokens, known: props.usage.cacheReadCalls },
    { label: t("usage.cacheWrite"), color: token("chart-write"), value: props.usage.cacheWriteTokens, known: props.usage.cacheWriteCalls },
    { label: t("usage.output"), color: token("chart-output"), value: props.usage.outputTokens, known: props.usage.outputCalls },
  ]);
  const active = () => parts().filter(part => part.value > 0);
  return (
    <View class="shrink-0 gap-[5px] px-3.5 pb-2.5">
      <View testID="overview-composition" class={`h-[5px] flex-row gap-0.5 rounded-full ${active().length ? "" : "bg-border"}`}>
        <Each of={active()}>
          {part => <View class="min-w-1 rounded-full" style={{ flexGrow: part().value, backgroundColor: part().color }} />}
        </Each>
      </View>
      <View class="flex-row flex-wrap items-center gap-x-4 gap-y-1">
        <Each of={parts()}>
          {part => (
            <View class="flex-row items-center gap-[5px]">
              <View class="size-[7px] rounded-full" style={{ backgroundColor: part().color }} />
              <Text class="text-xs text-muted-foreground">{part().label}</Text>
              <Text class="text-xs font-medium tabular-nums text-foreground">{subtotal(part().value, part().known, props.usage.requests)}</Text>
            </View>
          )}
        </Each>
        <If when={props.usage.unknownUsageCalls > 0}>
          <Text class="text-xs text-muted-foreground">{t("usage.partial", { count: compact(props.usage.unknownUsageCalls) })}</Text>
        </If>
      </View>
    </View>
  );
}

export function Overview(props: {
  active: boolean;
  snapshot: () => Snapshot;
  range: RangeFilter;
  query: (startMs: number, endMs: number, modelIds: string[], signal: AbortSignal) => Promise<Usage>;
  onScope: (scope?: DatedScope) => void;
  onCalls: (status: CallStatus, scope: DatedScope, filters: { metric?: MetricKey }) => void;
  onSetup: () => void;
  testing: ModelTesting;
}) {
  let lastRead = props.snapshot();
  const result = resource(() => props.active ? props.range : undefined, async (filter, info) => {
    lastRead = props.snapshot();
    const [startMs, endMs] = rangeBounds(filter, Date.now());
    const modelIds = filter.preset === "custom" ? filter.modelIds : [];
    const usage = await props.query(startMs, endMs, modelIds, info.signal);
    return { filter, usage, scope: { startMs, endMs, modelIds } };
  });
  const needsRefresh = computed(() => props.active && !result.loading() && props.snapshot() !== lastRead);
  effect(() => {
    if (!needsRefresh()) return;
    const timer = setTimeout(result.refetch, 250);
    return () => clearTimeout(timer);
  });
  const current = () => result()?.filter === props.range ? result() : undefined;
  effect(() => props.onScope(result.state() === "errored" ? undefined : current()?.scope));
  cleanup(() => props.onScope(undefined));
  function openCalls(status: CallStatus, metric?: MetricKey) {
    const data = current();
    if (data) props.onCalls(status, data.scope, { metric });
  }

  return (
    <View class="min-h-0 flex-1 gap-2.5">
      <If when={result.state() === "errored"} else={
        <If when={current()} else={
          <View class="flex-1 items-center justify-center"><Text class="text-xs text-muted-foreground">{t("nav.loading")}</Text></View>
        }>
          {data => (
            <>
              <View class="min-h-0 flex-1 overflow-hidden rounded-[14px] border border-border bg-card">
                <Metrics usage={data().usage} onCalls={openCalls} />
                <If when={props.testing.firstUse()} else={
                  <>
                    <CallLinks usage={data().usage} onCalls={openCalls} />
                    <Trend usage={data().usage} />
                    <Composition usage={data().usage} />
                  </>
                }>
                  <FirstUse data={props.snapshot()} disabled={props.testing.blocked()} start={props.onSetup} />
                </If>
              </View>
              <If when={!props.testing.firstUse()}>
                <If when={props.testing.nextStep()} else={<Heatmap usage={data().usage} />}>
                  {message => (
                    <View class="shrink-0 flex-row items-center gap-3 rounded-[14px] border border-border bg-card px-3.5 py-2.5">
                      <View class="min-w-0 flex-1"><SetupHint message={message()} /></View>
                      <Button testID="setup-dismiss" onPress={props.testing.dismiss}
                        class="h-7 shrink-0 justify-center rounded-lg px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                        <Text class="text-xs font-medium text-primary">{t("models.dismiss")}</Text>
                      </Button>
                    </View>
                  )}
                </If>
              </If>
            </>
          )}
        </If>
      }>
        <View class="flex-1 items-center justify-center gap-2">
          <Text role="alert" class="text-sm text-destructive">{t("usage.failed")}</Text>
          <Button testID="overview-retry" onPress={result.refetch} class="rounded-lg border border-border bg-card px-3 py-1.5 hover:bg-muted">
            <Text class="text-xs text-foreground">{t("nav.retry")}</Text>
          </Button>
        </View>
      </If>
    </View>
  );
}
