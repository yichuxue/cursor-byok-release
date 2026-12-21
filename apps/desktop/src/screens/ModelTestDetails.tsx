import type { DesktopGateway, ModelTestMetrics, ModelTestReceipt } from "../shell/GatewayTypes";
import { cleanup, effect, Text, View } from "nsh";
import { Button, Dialog } from "nsh/base";
import { t } from "nsh/i18n";
import { credentialIssue } from "../ui/GatewayError";
import { DEFAULT_TOAST_TIMEOUT, ToastViewport, useToast } from "../ui/Toast";
import { RequestAttempts } from "./CallAttempts";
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

function Metrics(props: { metrics: ModelTestMetrics }) {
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
        {t("modelTest.metricsHint")}
      </Text>
    </View>
  );
}

export function ModelTestDetails(props: { receipt: ModelTestReceipt; query: DesktopGateway["callAttempts"]; onHistory: (id: string) => void; close: () => void }) {
  const toast = useToast();
  const passed = () => props.receipt.status === "ok";
  const cancelled = () => props.receipt.status === "cancelled";
  const hasCallId = () => !!props.receipt.callId.trim();
  const status = () => passed() ? t("settings.ok") : cancelled() ? t("settings.cancelled") : t("settings.failed");
  const issue = () => credentialIssue(props.receipt.issue);
  effect(() => {
    const message = props.receipt.status === "failed" ? issue() : undefined;
    if (message) {
      toast.show({
        id: "model-test-details-issue",
        testID: "model-test-details-issue",
        tone: "error",
        message: () => t(message),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } else {
      toast.clear("model-test-details-issue");
    }
  });
  cleanup(() => toast.clear("model-test-details-issue"));
  return (
    <Dialog testID="model-test-dialog" accessibilityLabel={t("modelTest.title")} animation="fade" backdropClass="bg-black/45" onOpenChange={props.close}
      class={hasCallId()
        ? "m-auto h-[90%] max-h-[660px] w-[90%] max-w-[660px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
        : "m-auto w-[90%] max-w-[520px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"}>
      <View selectable class="shrink-0 gap-2.5 border-b border-border bg-muted/50 px-[18px] py-3">
        <View class="flex-row items-center justify-between gap-3">
          <Text testID="model-test-title" role="header" class="min-w-0 flex-1 text-sm font-semibold text-foreground">{t("modelTest.title")}</Text>
          <View class="shrink-0 flex-row items-center gap-2">
            <If when={hasCallId() && !passed() && !cancelled() ? props.receipt.detail : undefined}>
              {detail => (
                <Text testID="model-test-detail" class="rounded-full border border-destructive/30 bg-destructive/10 px-2 py-0.5 text-[11px] font-medium tabular-nums text-destructive">
                  {detail()}
                </Text>
              )}
            </If>
            <Text testID="model-test-status" accessibilityLabel={status()}
              class={`shrink-0 text-[13px] font-medium ${passed() ? "text-primary" : cancelled() ? "text-muted-foreground" : "text-destructive"}`}>{status()}</Text>
          </View>
        </View>
        <If when={passed() ? props.receipt.metrics : undefined}>
          {metrics => <Metrics metrics={metrics()} />}
        </If>
        <If when={cancelled()}>
          <Text testID="model-test-cancelled" class="text-xs text-muted-foreground">{t("modelTest.cancelled")}</Text>
        </If>
      </View>
      <If when={hasCallId()} else={
        <View selectable class="gap-2 px-[18px] py-4">
          <If when={props.receipt.detail?.trim()}>
            {detail => (
              <Text testID="model-test-detail" class="font-mono text-xs leading-relaxed text-destructive">
                {detail()}
              </Text>
            )}
          </If>
          <If when={props.receipt.metrics && Number.isSafeInteger(props.receipt.metrics.durationMs) && props.receipt.metrics.durationMs > 0}>
            <View class="flex-row items-center gap-2">
              <Text class="text-xs text-muted-foreground">{t("log.totalTime")}</Text>
              <Text class="text-xs font-medium tabular-nums text-foreground">{milliseconds(props.receipt.metrics!.durationMs)}</Text>
            </View>
          </If>
        </View>
      }>
        <RequestAttempts idTestID="model-test-id" callId={props.receipt.callId} query={props.query} onHistory={props.onHistory} />
      </If>
      <View class="shrink-0 flex-row justify-end border-t border-border px-[18px] py-3">
        <Button testID="model-test-close" accessibilityLabel={t("modelTest.close")} onPress={props.close}
          class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("modelTest.close")}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}
