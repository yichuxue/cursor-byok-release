import type { CallQuery, Gateway } from "cursor-byok/native";
import { Image, Scroll, Text, token, View } from "nsh";
import { Button, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import closeIcon from "../../assets/mdi/close.svg";
import { createOperation } from "../ui/Operation";
import { count } from "./CallFormat";

export function createCallExport(gateway: Pick<Gateway, "exportCalls" | "cancelExport">) {
  return createOperation(
    (query: CallQuery) => gateway.exportCalls(query, { title: t("log.exportTitle"), saveLabel: t("log.exportSave") }),
    () => gateway.cancelExport(),
    result => result.cancelled,
  );
}

export type CallExportState = ReturnType<typeof createCallExport>;

function truncationAdvice(reasons: string[]) {
  const messages = new Set<string>();
  for (const reason of reasons) {
    switch (reason) {
      case "record_bytes": messages.add(t("log.exportReasonRecord")); break;
      case "bytes": messages.add(t("log.exportReasonBytes")); break;
      case "calls": messages.add(t("log.exportReasonCalls")); break;
      case "attempts_per_call": messages.add(t("log.exportReasonAttempts")); break;
    }
  }
  return messages.size ? [...messages].join("\n") : t("log.exportReasonUnknown");
}

export function CallExportButton(props: { state: CallExportState; query: () => CallQuery; disabled: boolean }) {
  return (
    <Button testID="calls-export" disabled={props.disabled || props.state.running()}
      accessibilityLabel={t("log.export")}
      onPress={() => { void props.state.start(props.query()); }}
      tooltip={
        <Tooltip class="max-w-[360px] gap-1 rounded-lg border border-border bg-card px-3 py-2 shadow-sm">
          <Text class="text-xs text-foreground">{t("log.exportHint")}</Text>
          <Text class="text-xs text-muted-foreground">{t("log.exportLimits")}</Text>
        </Tooltip>
      }
      class="h-8 shrink-0 justify-center rounded-lg border border-border bg-card px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
      <Text class="text-xs font-medium text-foreground">{t("log.export")}</Text>
    </Button>
  );
}

export function CallExportStatus(props: { state: CallExportState }) {
  const failed = () => props.state.status() === "failed" || props.state.cancelFailed();
  const truncated = () => props.state.status() === "completed" && props.state.result()?.truncated;
  const message = () => {
    if (props.state.cancelFailed()) return t("log.exportCancelFailed");
    switch (props.state.status()) {
      case "running": return t(props.state.cancelling() ? "log.exportStopping" : "log.exportRunning");
      case "cancelled": return t("log.exportCancelled");
      case "failed": return t("log.exportFailed");
      case "completed": {
        const result = props.state.result()!;
        if (result.truncated && !result.exportedCalls) {
          return t("log.exportEmptyPartial", { total: count(result.totalCalls), file: result.fileName });
        }
        return t(result.truncated ? "log.exportPartial" : "log.exportDone", {
          calls: count(result.exportedCalls), total: count(result.totalCalls),
          attempts: count(result.exportedAttempts), omitted: count(result.omittedAttempts), file: result.fileName,
        });
      }
      default: return "";
    }
  };
  return (
    <If when={props.state.status() !== "idle"}>
      <View class="shrink-0 flex-row items-center gap-2 rounded-lg border border-border bg-card px-3 py-2">
        <View class="min-w-0 flex-1 gap-1">
          <Text testID="calls-export-status" role={failed() || truncated() ? "alert" : undefined}
            accessibilityLiveRegion="polite" class={failed() ? "text-xs text-destructive" : "text-xs text-foreground"}>
            {message()}
          </Text>
          <If when={truncated() ? props.state.result() : undefined}>
            {result => (
              <Scroll class="max-h-24" contentClass="pr-2">
                <Text testID="calls-export-reasons" role="text" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">
                  {truncationAdvice(result().truncationReasons)}
                </Text>
              </Scroll>
            )}
          </If>
          <If when={props.state.running()}>
            <Text class="text-xs text-muted-foreground">{t("log.exportHint")}</Text>
            <Text class="text-xs text-muted-foreground">{t("settings.saveDialogHint")}</Text>
          </If>
        </View>
        <If when={props.state.running()} else={
          <Button testID="calls-export-dismiss" accessibilityLabel={t("log.exportDismiss")} onPress={props.state.dismiss}
            class="size-6 shrink-0 items-center justify-center rounded-md hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
            <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
          </Button>
        }>
          <Button testID="calls-export-cancel" disabled={props.state.cancelling()} onPress={props.state.cancel}
            class="h-7 shrink-0 justify-center rounded-md border border-border px-2 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs text-foreground">{t("settings.cancel")}</Text>
          </Button>
        </If>
      </View>
    </If>
  );
}
