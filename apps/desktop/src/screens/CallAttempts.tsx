import type { CallAttempt, CallRow, DesktopGateway } from "../shell/GatewayTypes";
import { cleanup, computed, effect, Image, type JSX, resource, type Resource, Scroll, signal, Text, token, View, type ViewRef } from "nsh";
import { Button, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import downIcon from "../../assets/mdi/chevron-down.svg";
import rightIcon from "../../assets/mdi/chevron-right.svg";
import { scrollbar } from "../ui/Scrollbar";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";
import { count, elapsed, sendPhase, statusLabel, time, trimCallSearch } from "./CallFormat";
import { protocols } from "./ModelProtocol";
import { callCost } from "./UsageFormat";

function attemptError(kind: CallAttempt["errorKind"]) {
  switch (kind) {
    case "model_revoked": return t("log.attemptModelRevoked");
    case "configuration": return t("log.attemptConfiguration");
    case "provider": return t("log.attemptProvider");
    case "store": return t("log.attemptStore");
    case "capacity": return t("log.attemptCapacity");
    case "internal": return t("log.attemptInternal");
    case "timeout": return t("log.attemptTimeout");
  }
}

function finishReason(reason: CallAttempt["finishReason"]) {
  switch (reason) {
    case "stop": return t("log.finishStop");
    case "length": return t("log.finishLength");
    case "tool_use": return t("log.finishToolUse");
    default: return "—";
  }
}

function sentOutputLimit({ sendState, maxOutputTokens }: CallAttempt) {
  if (sendState !== "send_started" && sendState !== "response_received") return "—";
  if (maxOutputTokens == null || !Number.isInteger(maxOutputTokens) || maxOutputTokens < 1 || maxOutputTokens > 2_147_483_647) return "—";
  return count(maxOutputTokens);
}

function AttemptFields(props: { number: number; fields: { id: string; label: string; value: string }[] }) {
  return (
    <Each of={props.fields}>
      {field => (
        <View class="flex-row items-center gap-2">
          <Text class="max-w-[64%] shrink-0 text-xs text-muted-foreground">{field().label}</Text>
          <Text testID={`attempt-${props.number}-${field().id}`} accessibilityLabel={field().value} accessibilityDescription={field().label}
            class="min-w-0 flex-1 truncate text-end text-xs tabular-nums text-foreground" tooltip={
              <Tooltip class="max-w-[360px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                <Text class="text-xs text-foreground">{field().value}</Text>
              </Tooltip>
            }>{field().value}</Text>
        </View>
      )}
    </Each>
  );
}

function AttemptSection(props: {
  number: number;
  section: "timeline" | "details" | "usage";
  title: string;
  estimate?: string;
  summary?: JSX.Element;
  children: JSX.Element;
}) {
  const expanded = signal(false);
  let details: ViewRef;
  const label = () => [t("log.attemptNumber", { number: String(props.number) }), props.title, props.estimate].filter(Boolean).join(" · ");
  return (
    <View ref={view => { details = view; }} class="gap-1">
      <Button testID={`attempt-${props.number}-${props.section}`} style={{ userSelect: "none" }} expanded={expanded()} accessibilityLabel={label()}
        onPress={() => { expanded.set(!expanded()); if (expanded()) details.reveal({ vertical: "nearest", animated: false }); }}
        class="h-6 cursor-pointer flex-row items-center gap-1 rounded-md bg-muted/50 px-1.5 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
        <Image src={expanded() ? downIcon : rightIcon} class="size-3.5 shrink-0" style={{ tintColor: token("muted-foreground") }} />
        <Text class="min-w-0 flex-1 truncate text-xs font-medium text-foreground">{props.title}</Text>
        <If when={props.estimate}>
          {estimate => <Text testID={`attempt-${props.number}-cost`} class="text-xs font-medium tabular-nums text-foreground">{estimate()}</Text>}
        </If>
      </Button>
      <If when={expanded()} else={props.summary}>{props.children}</If>
    </View>
  );
}

function AttemptTimes(props: { attempt: CallAttempt; full?: boolean }) {
  const events = computed(() => {
    const attempt = props.attempt;
    return [
      { id: "created", label: t("log.attemptCreated"), timestamp: attempt.createdAtMs },
      { id: "sent", label: t("log.attemptSent"), timestamp: attempt.startedAtMs, summary: true },
      { id: "response", label: t("log.attemptResponse"), timestamp: attempt.responseAtMs, summary: true },
      { id: "first-event-at", label: t("log.attemptFirstEvent"), timestamp: attempt.firstEventAtMs },
      { id: "first-text-at", label: t("log.attemptFirstText"), timestamp: attempt.firstTextAtMs },
      { id: "finished", label: t("log.attemptFinished"), timestamp: attempt.finishedAtMs, summary: true },
    ].filter(event => props.full || event.summary);
  });
  return (
    <View class="gap-0.5">
      <Each of={events()}>
        {event => (
          <View class="flex-row items-center gap-2">
            <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{event().label}</Text>
            <Text testID={`attempt-${props.attempt.number}-${event().id}`} accessibilityDescription={event().label}
              class="shrink-0 text-xs tabular-nums text-foreground">{time(event().timestamp, props.full ? "milliseconds" : "seconds")}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

function AttemptDetails(props: { attempt: CallAttempt }) {
  const fields = computed(() => {
    const attempt = props.attempt;
    const protocol = attempt.protocol === "plugin" ? t("log.attemptPlugin") : protocols.find(item => item.value === attempt.protocol)?.label;
    return [
      { id: "requested", label: t("log.requested"), value: attempt.modelId || "—" },
      { id: "reported", label: t("log.reported"), value: attempt.responseModelId || "—" },
      { id: "protocol", label: t("models.protocol"), value: protocol || "—" },
      { id: "output-limit", label: t("log.attemptOutputLimit"), value: sentOutputLimit(attempt) },
      { id: "first-byte", label: t("log.firstByte"), value: elapsed(attempt.ttfbMs ?? -1) },
      { id: "first-text", label: t("log.firstText"), value: elapsed(attempt.ttftMs ?? -1) },
      { id: "reason", label: t("log.finishReason"), value: finishReason(attempt.finishReason) },
    ];
  });
  return (
    <View class="gap-0.5">
      <AttemptFields number={props.attempt.number} fields={fields()} />
    </View>
  );
}

function AttemptUsage(props: { attempt: CallAttempt }) {
  const usage = computed(() => [
    { id: "total", label: t("usage.total"), value: count(props.attempt.totalTokens ?? -1) },
    { id: "input", label: t("usage.input"), value: count(props.attempt.inputTokens ?? -1) },
    { id: "uncached", label: t("usage.uncached"), value: count(props.attempt.freshInputTokens ?? -1) },
    { id: "cacheRead", label: t("pricing.cacheRead"), value: count(props.attempt.cacheReadTokens ?? -1) },
    { id: "cacheWrite", label: t("pricing.cacheWrite"), value: count(props.attempt.cacheWriteTokens ?? -1) },
    { id: "output", label: t("usage.output"), value: count(props.attempt.outputTokens ?? -1) },
    { id: "reasoning", label: t("usage.reasoning"), value: count(props.attempt.reasoningTokens ?? -1) },
  ]);
  const rates = computed(() => (["input", "output", "cacheRead", "cacheWrite"] as const).map(field => ({
    id: `${field}-price`, label: t(`pricing.${field}`), value: String(props.attempt[`${field}PerMillion`] ?? "—"),
  })));
  return (
    <View class="gap-0.5">
      <AttemptFields number={props.attempt.number} fields={usage()} />
      <Text testID={`attempt-${props.attempt.number}-unit`} class="mt-1 border-t border-border pt-1 text-xs font-medium text-foreground">{t("pricing.unit")}</Text>
      <AttemptFields number={props.attempt.number} fields={rates()} />
      <Text class="mt-1 text-xs text-muted-foreground">{props.attempt.estimatedCostUsd == null ? t("log.attemptUnpriced") : t("log.callPrice")}</Text>
    </View>
  );
}

function Attempt(props: { attempt: CallAttempt }) {
  const title = () => t("log.attemptNumber", { number: String(props.attempt.number) });
  const estimate = () => callCost(props.attempt.estimatedCostUsd ?? -1);
  const phase = () => {
    switch (sendPhase(props.attempt)) {
      case "cancelled_before_send": return t("log.attemptCancelledBeforeSend");
      case "failed_before_send": return t("log.attemptBeforeSend");
      case "send_started": return t("log.attemptStarted");
      case "response_received": return t("log.attemptResponded");
      default: return t("log.attemptUnknown");
    }
  };
  const fields = computed(() => {
    const { destination, durationMs, httpStatus } = props.attempt;
    return [
      { id: "destination", label: t("log.destination"), value: destination || "—" },
      { id: "http", label: t("log.http"), value: httpStatus == null ? "—" : String(httpStatus) },
      { id: "duration", label: t("log.totalTime"), value: elapsed(durationMs ?? -1) },
    ];
  });
  return (
    <View testID={`call-attempt-${props.attempt.number}`} selectable class="gap-1 rounded-lg border border-border p-2.5">
      <View class="flex-row items-center gap-2">
        <Text class="min-w-0 flex-1 text-xs font-semibold text-foreground">{title()}</Text>
        <Text testID={`attempt-${props.attempt.number}-status`} class="text-xs text-muted-foreground">{statusLabel(props.attempt.status)}</Text>
      </View>
      <Text testID={`attempt-${props.attempt.number}-phase`} class="mb-1 text-xs text-muted-foreground">{phase()}</Text>
      <If when={attemptError(props.attempt.errorKind)}>
        {message => <Text testID={`attempt-${props.attempt.number}-error`} class="text-xs text-destructive">{message()}</Text>}
      </If>
      <AttemptFields number={props.attempt.number} fields={fields()} />
      <AttemptSection number={props.attempt.number} section="timeline" title={t("log.attemptTimeline")}
        summary={<AttemptTimes attempt={props.attempt} />}>
        <AttemptTimes attempt={props.attempt} full />
      </AttemptSection>
      <AttemptSection number={props.attempt.number} section="details" title={t("log.attemptDetails")}>
        <AttemptDetails attempt={props.attempt} />
      </AttemptSection>
      <AttemptSection number={props.attempt.number} section="usage" title={t("log.attemptUsage")} estimate={estimate()}>
        <AttemptUsage attempt={props.attempt} />
      </AttemptSection>
    </View>
  );
}

type CallAttemptsProps = { call: CallRow; query: DesktopGateway["callAttempts"] };

export function CallAttempts(props: CallAttemptsProps) {
  return (
    <Each of={[props.call]} key={call => JSON.stringify([call.route, call.id])}>
      {call => <AttemptHistory call={call()} query={props.query} />}
    </Each>
  );
}

function AttemptHistory(props: CallAttemptsProps) {
  const result = resource(() => props.call, call => call.route === "cursor_official" || !trimCallSearch(call.id) ? [] : props.query(call.id));
  return (
    <View class="min-h-0 flex-1 gap-2">
      <Text testID="call-attempts-context" accessibilityLabel={`${props.call.model || "—"} · ${statusLabel(props.call.status)}`}
        accessibilityState={{ busy: result.loading() }} class="truncate text-xs font-medium text-foreground">
        {props.call.model || "—"} · {statusLabel(props.call.status)}
      </Text>
      <AttemptList result={result} official={props.call.route === "cursor_official"} />
    </View>
  );
}

export function RequestAttempts(props: { callId: string; query: DesktopGateway["callAttempts"]; idTestID: string; onHistory: (id: string) => void }) {
  const result = resource(() => props.callId, id => trimCallSearch(id) ? props.query(id) : []);
  return (
    <View class="min-h-0 flex-1 gap-2 px-[18px] py-3">
      <View class="shrink-0 flex-row items-center gap-2">
        <Text class="shrink-0 text-xs font-medium text-muted-foreground">{t("log.callId")}</Text>
        <View selectable class="min-w-0 flex-1">
          <Text testID={props.idTestID} accessibilityLabel={props.callId} accessibilityState={{ busy: result.loading() }}
            class="font-mono text-xs text-foreground">{props.callId}</Text>
        </View>
        <Button testID="request-call-history" accessibilityLabel={t("log.openCall")} disabled={!trimCallSearch(props.callId)}
          onPress={() => props.onHistory(props.callId)}
          class="h-6 shrink-0 justify-center rounded-md px-2 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-xs font-medium text-primary">{t("log.openCall")}</Text>
        </Button>
      </View>
      <AttemptList result={result} />
    </View>
  );
}

function AttemptList(props: { result: Resource<CallAttempt[]>; official?: boolean }) {
  const result = props.result;
  const toast = useToast();
  effect(() => {
    if (result.state() === "errored") {
      toast.show({
        id: "call-attempts-error",
        testID: "call-attempts-error",
        tone: "error",
        message: () => t("log.attemptsFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } else {
      toast.clear("call-attempts-error");
    }
  });
  cleanup(() => toast.clear("call-attempts-error"));
  return (
    <If when={result.state() !== "errored"} else={
      <View class="items-start gap-2 py-2">
        <Button testID="call-attempts-retry" onPress={result.refetch}
          class="rounded-lg border border-border px-3 py-1.5 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-xs text-foreground">{t("nav.retry")}</Text>
        </Button>
      </View>
    }>
      <If when={result.error() === undefined ? result() : undefined} else={
        <Text testID="call-attempts-loading" accessibilityLiveRegion="polite" class="py-2 text-xs text-muted-foreground">{t("log.attemptsLoading")}</Text>
      }>
        {attempts => (
          <If when={attempts().length > 0} else={
            <Text testID="call-attempts-empty" class="py-2 text-xs text-muted-foreground">
              {t(props.official ? "log.attemptsOfficial" : "log.attemptsEmpty")}
            </Text>
          }>
            <Scroll testID="call-attempts-list" scrollbar={scrollbar(t("log.attempts"))}
              class="min-h-0 flex-1" contentClass="gap-2 pr-3">
              <Each of={attempts()} key={attempt => attempt.id}>{attempt => <Attempt attempt={attempt()} />}</Each>
            </Scroll>
          </If>
        )}
      </If>
    </If>
  );
}
