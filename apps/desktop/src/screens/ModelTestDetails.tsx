import type { Gateway, ModelTestMetrics, ModelTestReceipt } from "cursor-byok/native";
import { Text, View } from "nsh";
import { Button, Dialog } from "nsh/base";
import { t } from "nsh/i18n";
import { credentialIssue } from "../ui/GatewayError";
import { RequestAttempts } from "./CallAttempts";
import { type ModelTestKind, testStatus, testTitle, toolProbe } from "./ModelTest";
import { tokenCount } from "./UsageFormat";

function milliseconds(value?: number | null) {
  return value != null && Number.isSafeInteger(value) && value >= 0 ? `${value} ms` : "—";
}

function metricValue(value: string, estimated: boolean) {
  return estimated ? t("modelTest.estimated", { value }) : value;
}

function output(metrics: ModelTestMetrics) {
  const tokens = metrics.outputTokens;
  return typeof tokens === "string" && /^\d+$/.test(tokens) ? metricValue(tokenCount(tokens), metrics.tokensEstimated) : "—";
}

function throughput(metrics: ModelTestMetrics) {
  const rate = metrics.tokensPerSecond;
  if (!Number.isSafeInteger(metrics.durationMs) || metrics.durationMs <= 0 || rate == null || !Number.isFinite(rate) || rate < 0) return "—";
  const formatted = rate > 0 && rate < 0.01 ? "<0.01" : String(Number(rate.toFixed(2)));
  return metricValue(`${tokenCount(formatted)}/s`, metrics.tokensEstimated);
}

function Metric(props: { id: string; label: string; value: string }) {
  return (
    <View class="min-w-0 flex-1 gap-0.5">
      <Text class="text-xs text-muted-foreground">{props.label}</Text>
      <Text testID={props.id} accessibilityLabel={props.value} accessibilityDescription={props.label}
        class="text-[13px] font-semibold tabular-nums text-foreground">{props.value}</Text>
    </View>
  );
}

function metricsHint(kind: ModelTestKind) {
  if (kind === "image") return t("modelTest.imageMetricsHint");
  if (kind === "tool") return t("modelTest.toolMetricsHint", { probe: toolProbe });
  return t("modelTest.metricsHint");
}

function Metrics(props: { metrics: ModelTestMetrics; kind: ModelTestKind }) {
  return (
    <View class="gap-2">
      <View class="flex-row gap-3">
        <Metric id="test-first-event" label={t("modelTest.firstEvent")} value={milliseconds(props.metrics.firstValidResponseMs)} />
        <Metric id="test-duration" label={t("log.totalTime")} value={milliseconds(props.metrics.durationMs)} />
      </View>
      <View class="flex-row gap-3">
        <Metric id="test-output" label={t("usage.output")} value={output(props.metrics)} />
        <Metric id="test-throughput" label={t("modelTest.throughput")} value={throughput(props.metrics)} />
      </View>
      <Text testID="test-metrics-hint" role="text" class="text-xs text-muted-foreground">
        {metricsHint(props.kind)}
      </Text>
    </View>
  );
}

export function ModelTestDetails(props: { receipt: ModelTestReceipt; kind: ModelTestKind; query: Gateway["callAttempts"]; onHistory: (id: string) => void; close: () => void }) {
  const passed = () => props.receipt.status === "ok";
  const cancelled = () => props.receipt.status === "cancelled";
  const status = () => testStatus(props.kind, passed() ? "ok" : cancelled() ? "cancelled" : "failed");
  const issue = () => credentialIssue(props.receipt.issue);
  return (
    <Dialog testID="model-test-dialog" accessibilityLabel={testTitle(props.kind)} animation="fade" backdropClass="bg-black/45" onOpenChange={props.close}
      class="m-auto h-[90%] max-h-[660px] w-[90%] max-w-[660px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="shrink-0 gap-2.5 border-b border-border bg-muted/50 px-[18px] py-3">
        <View class="flex-row items-center justify-between gap-3">
          <Text testID="model-test-title" role="header" class="min-w-0 flex-1 text-sm font-semibold text-foreground">{testTitle(props.kind)}</Text>
          <Text testID="model-test-status" accessibilityLabel={status()}
            class={`shrink-0 text-[13px] font-medium ${passed() ? "text-primary" : cancelled() ? "text-muted-foreground" : "text-destructive"}`}>{status()}</Text>
        </View>
        <If when={passed() ? props.receipt.metrics : undefined}>
          {metrics => <Metrics metrics={metrics()} kind={props.kind} />}
        </If>
        <If when={cancelled()}>
          <Text testID="model-test-cancelled" class="text-xs text-muted-foreground">{t("modelTest.cancelled")}</Text>
        </If>
        <If when={props.receipt.status === "failed" ? issue() : undefined}>
          {message => <Text class="text-xs text-destructive">{t(message())}</Text>}
        </If>
      </View>
      <RequestAttempts idTestID="model-test-id" callId={props.receipt.callId} query={props.query} onHistory={props.onHistory} />
      <View class="shrink-0 flex-row justify-end border-t border-border px-[18px] py-3">
        <Button testID="model-test-close" accessibilityLabel={t("modelTest.close")} onPress={props.close}
          class="h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("modelTest.close")}</Text>
        </Button>
      </View>
    </Dialog>
  );
}
