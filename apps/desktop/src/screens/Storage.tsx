import type { Gateway, StoragePreview } from "cursor-byok/native";
import { cleanup, signal, Text, View, type ViewRef } from "nsh";
import { Button, Radio, RadioGroup } from "nsh/base";
import { t } from "nsh/i18n";
import { createOperation } from "../ui/Operation";
import { count } from "./CallFormat";

const scopes = ["details", "all"] as const;
const ranges = [0, 30, 90, 365] as const;

function unavailable(result: StoragePreview): "storage.pastOnly" | "storage.activeBlocked" | "storage.noRecords" | "storage.stale" | undefined {
  if (result.beforeMs == null) return "storage.pastOnly";
  if (result.activeCalls || result.activeAttempts || result.activeTraces) return "storage.activeBlocked";
  if (!Object.values(result.affected).some(value => value > 0)) return "storage.noRecords";
  if (!result.previewOnly || !result.cleanupId?.trim()) return "storage.stale";
}

export function createStoragePreview(gateway: Pick<Gateway, "storagePreview" | "cancelStoragePreview" | "clearStatistics">) {
  const scope = signal<(typeof scopes)[number]>("details");
  const days = signal<(typeof ranges)[number]>(0);
  const outcome = signal<"cleaning" | "cleaned" | "stale" | "cleanupFailed">();
  let expiry: number | undefined;
  cleanup(() => clearTimeout(expiry));
  const operation = createOperation(
    async () => {
      const selectedScope = scope();
      const beforeMs = days() ? Date.now() - days() * 86_400_000 : undefined;
      const preview = await gateway.storagePreview({ scope: selectedScope, beforeMs });
      if (preview && (preview.scope !== selectedScope || (preview.beforeMs ?? undefined) !== beforeMs)) {
        throw new Error("storage preview mismatch");
      }
      return preview;
    },
    () => gateway.cancelStoragePreview(),
    result => result === null,
  );
  const busy = () => operation.running() || outcome() === "cleaning";

  function reset() {
    clearTimeout(expiry);
    operation.dismiss();
    outcome.set(undefined);
  }

  function selectScope(value: (typeof scopes)[number]) {
    if (busy()) return;
    reset();
    scope.set(value);
  }

  function selectDays(value: (typeof ranges)[number]) {
    if (busy()) return;
    reset();
    days.set(value);
  }

  async function start() {
    if (busy()) return;
    reset();
    await operation.start(undefined);
    const result = operation.result();
    if (!result || unavailable(result)) return;
    expiry = setTimeout(() => {
      if (operation.status() !== "completed" || operation.result() !== result) return;
      operation.dismiss();
      outcome.set("stale");
    }, 120_000);
  }

  async function clear(result: StoragePreview) {
    if (busy() || operation.status() !== "completed" || result !== operation.result()
      || !days() || result.scope !== scope() || unavailable(result) || !result.cleanupId) return;
    clearTimeout(expiry);
    outcome.set("cleaning");
    operation.dismiss();
    try {
      outcome.set(await gateway.clearStatistics(result.cleanupId) ? "cleaned" : "stale");
    } catch {
      outcome.set("cleanupFailed");
    }
  }

  return { ...operation, scope, days, selectScope, selectDays, start, busy, outcome, clear };
}

export type StoragePreviewState = ReturnType<typeof createStoragePreview>;

function Result(props: { result: StoragePreview; clear: (result: StoragePreview) => void }) {
  const confirmation = signal<StoragePreview>();
  let summary: ViewRef;
  let active = true;
  cleanup(() => { active = false; });
  function prepare() {
    if (!active || unavailable(props.result)) return;
    confirmation.set(props.result);
    summary.reveal({ vertical: "start", animated: false });
  }
  function confirm() {
    const approved = confirmation();
    if (!active || !approved || approved !== props.result) return;
    confirmation.set(undefined);
    props.clear(approved);
  }
  const rows = () => [
    ["calls", props.result.affected.calls],
    ["attempts", props.result.affected.attempts],
    ["requests", props.result.affected.requests],
    ["responseChunks", props.result.affected.responseChunks],
    ["traces", props.result.affected.traces],
    ["artifacts", props.result.affected.artifacts],
    ["blobs", props.result.affected.blobs],
  ] as const;
  return (
    <View testID="storage-preview-result" ref={ref => { summary = ref; }} class="gap-2 rounded-lg border border-border bg-muted/30 p-3">
      <Text testID="storage-result-scope" role="text" class="text-xs font-semibold text-foreground">{t(props.result.scope === "all" ? "storage.all" : "storage.details")}</Text>
      <Text testID="storage-cutoff" role="text" class="text-xs text-muted-foreground">{props.result.beforeMs == null ? t("storage.entireHistory")
        : t("storage.before", { time: new Date(props.result.beforeMs).toISOString().replace("T", " ").replace("Z", " UTC") })}</Text>
      <Text class="text-xs text-foreground">{t("storage.matched", {
        calls: count(props.result.matchedCalls), traces: count(props.result.matchedTraces),
      })}</Text>
      <View class="flex-row flex-wrap gap-x-6 gap-y-1">
        <Each of={rows()}>{row => (
          <View class="min-w-[180px] flex-row gap-3">
            <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{t(`storage.${row()[0]}`)}</Text>
            <Text testID={`storage-affected-${row()[0]}`} class="text-xs tabular-nums text-foreground">{count(row()[1])}</Text>
          </View>
        )}</Each>
      </View>
      <Text testID="storage-logical-bytes" class="text-xs text-foreground">{t("storage.logicalBytes", { bytes: count(props.result.logicalContentBytes) })}</Text>
      <If when={!confirmation()}>
        <Text class="text-xs text-muted-foreground">{t("storage.shared", { count: count(props.result.retainedSharedBlobs) })}</Text>
        <Text testID="storage-active" role={props.result.activeCalls || props.result.activeAttempts || props.result.activeTraces ? "alert" : undefined}
          class="text-xs text-muted-foreground">{t("storage.active", {
            calls: count(props.result.activeCalls), attempts: count(props.result.activeAttempts), traces: count(props.result.activeTraces),
          })}</Text>
        <Text class="text-xs text-muted-foreground">{t("storage.snapshot")}</Text>
      </If>
      <If when={unavailable(props.result)} else={
        <If when={confirmation() === props.result} else={
          <Button testID="storage-prepare" accessibilityLabel={t("storage.cleanup")} onPress={prepare}
            class="h-8 self-start justify-center rounded-lg border border-border bg-card px-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs font-medium text-foreground">{t("storage.cleanup")}</Text>
          </Button>
        }>
          <View testID="storage-confirmation" class="gap-2 border-t border-destructive/30 pt-2">
            <Text testID="storage-warning" role="alert" class="text-xs font-medium text-destructive">{t("storage.confirmHint")}</Text>
            <View class="flex-row items-center justify-between gap-3">
              <Button testID="storage-back" accessibilityLabel={t("storage.back")} onPress={() => confirmation.set(undefined)}
                class="h-8 justify-center rounded-lg border border-border bg-card px-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
                <Text class="text-xs font-medium text-foreground">{t("storage.back")}</Text>
              </Button>
              <Button testID="storage-confirm" accessibilityLabel={t("storage.confirmCleanup")} accessibilityHint={t("storage.confirmHint")} onPress={confirm}
                class="h-8 justify-center rounded-lg border border-destructive bg-destructive/10 px-3 hover:bg-destructive/20 focus-visible:ring-2 focus-visible:ring-destructive">
                <Text class="text-xs font-semibold text-destructive">{t("storage.confirmCleanup")}</Text>
              </Button>
            </View>
          </View>
        </If>
      }>
        {reason => <Text testID="storage-blocked" role="text" class="text-xs font-medium text-foreground">{t(reason())}</Text>}
      </If>
    </View>
  );
}

export function Storage(props: { state: StoragePreviewState }) {
  const state = props.state;
  const message = () => {
    if (state.cancelFailed()) return t("storage.cancelFailed");
    switch (state.status()) {
      case "running": return t(state.cancelling() ? "storage.stopping" : "storage.running");
      case "completed": return t("storage.completed");
      case "cancelled": return t("storage.cancelled");
      case "failed": return t("storage.failed");
      default: return "";
    }
  };
  const failed = () => state.status() === "failed" || state.cancelFailed();
  return (
    <View class="gap-3 border-t border-border px-[18px] py-3.5">
      <Text role="header" class="text-[13px] font-semibold text-foreground">{t("storage.title")}</Text>
      <Text class="text-xs text-muted-foreground">{t("storage.readOnly")}</Text>
      <RadioGroup axis="horizontal" accessibilityLabel={t("storage.scope")} class="flex-row flex-wrap gap-2">
        <Each of={scopes}>{value => (
          <Radio testID={`storage-scope-${value()}`} checked={state.scope() === value()} disabled={state.busy()}
            accessibilityLabel={t(`storage.${value()}`)} onChange={({ checked }) => { if (checked) state.selectScope(value()); }}
            class={`h-8 justify-center rounded-lg border px-3 focus-visible:ring-2 focus-visible:ring-primary disabled:opacity-50 ${state.scope() === value() ? "border-primary bg-primary/10" : "border-border hover:bg-muted"}`}>
            <Text class="text-xs text-foreground">{t(`storage.${value()}`)}</Text>
          </Radio>
        )}</Each>
      </RadioGroup>
      <RadioGroup axis="horizontal" accessibilityLabel={t("storage.range")} class="flex-row flex-wrap gap-2">
        <Each of={ranges}>{days => (
          <Radio testID={`storage-days-${days()}`} checked={state.days() === days()} disabled={state.busy()}
            accessibilityLabel={t(days() ? "storage.olderThan" : "storage.entireHistory", { days: days() })}
            onChange={({ checked }) => { if (checked) state.selectDays(days()); }}
            class={`h-8 justify-center rounded-lg border px-3 focus-visible:ring-2 focus-visible:ring-primary disabled:opacity-50 ${state.days() === days() ? "border-primary bg-primary/10" : "border-border hover:bg-muted"}`}>
            <Text class="text-xs text-foreground">{t(days() ? "storage.olderThan" : "storage.entireHistory", { days: days() })}</Text>
          </Radio>
        )}</Each>
      </RadioGroup>
      <View class="flex-row flex-wrap gap-2">
        <Button testID="storage-preview" accessibilityLabel={t("storage.preview")} disabled={state.busy()} onPress={state.start}
          class="h-8 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-xs font-medium text-foreground">{t("storage.preview")}</Text>
        </Button>
        <If when={state.running()}>
          <Button testID="storage-cancel" accessibilityLabel={t("storage.cancel")} disabled={state.cancelling()} onPress={state.cancel}
            class="h-8 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs text-foreground">{t("storage.cancel")}</Text>
          </Button>
        </If>
      </View>
      <If when={state.status() !== "idle"}>
        <Text testID="storage-status" role={failed() ? "alert" : undefined} accessibilityLiveRegion="polite"
          class={failed() ? "text-xs text-destructive" : "text-xs text-foreground"}>{message()}</Text>
      </If>
      <If when={state.outcome()}>{outcome => (
        <Text testID="storage-cleanup-status" role={outcome() === "stale" || outcome() === "cleanupFailed" ? "alert" : "text"} accessibilityLiveRegion="polite"
          class={outcome() === "stale" || outcome() === "cleanupFailed" ? "text-xs text-destructive" : "text-xs text-foreground"}>{t(`storage.${outcome()}`)}</Text>
      )}</If>
      <If when={state.status() === "completed" ? state.result() : undefined}>{result => <Result result={result()} clear={state.clear} />}</If>
      <Text class="text-xs text-muted-foreground">{t("storage.bytesHint")}</Text>
    </View>
  );
}
