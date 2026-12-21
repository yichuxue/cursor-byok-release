import type { CallQuery, DesktopGateway } from "../shell/GatewayTypes";
import { cleanup, effect, Text } from "nsh";
import { Button, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import { createOperation } from "../ui/Operation";
import { DEFAULT_TOAST_TIMEOUT, type ToastController } from "../ui/Toast";
import { count } from "./CallFormat";

export function createCallExport(gateway: Pick<DesktopGateway, "exportCalls" | "cancelExport">) {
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
      class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border bg-card px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
      <Text class="text-xs font-medium text-foreground">{t("log.export")}</Text>
    </Button>
  );
}

const EXPORT_TOAST_ID = "calls-export";

export function bindCallExportToast(state: CallExportState, toast: ToastController) {
  const failed = () => state.status() === "failed" || state.cancelFailed();
  const truncated = () => state.status() === "completed" && !!state.result()?.truncated;
  const message = () => {
    if (state.cancelFailed()) return t("log.exportCancelFailed");
    switch (state.status()) {
      case "running": return t(state.cancelling() ? "log.exportStopping" : "log.exportRunning");
      case "cancelled": return t("log.exportCancelled");
      case "failed": return t("log.exportFailed");
      case "completed": {
        const result = state.result();
        if (!result) return "";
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

  effect(() => {
    const currentStatus = state.status();
    const cancelFailed = state.cancelFailed();
    const isTruncated = truncated();
    if (currentStatus === "idle") {
      toast.clear(EXPORT_TOAST_ID);
      return;
    }
    const isRunning = currentStatus === "running";
    const isError = currentStatus === "failed" || cancelFailed;
    const tone = isError ? "error" : isTruncated ? "warning" : currentStatus === "completed" ? "success" : "info";
    const persistent = isRunning || isTruncated || cancelFailed;
    toast.show({
      id: EXPORT_TOAST_ID,
      testID: "calls-export-status",
      tone,
      role: () => (failed() || truncated() ? "alert" : undefined),
      message,
      description: () => {
        const result = truncated() ? state.result() : undefined;
        return result ? truncationAdvice(result.truncationReasons) : undefined;
      },
      descriptionTestID: "calls-export-reasons",
      hints: () => state.running() ? [t("log.exportHint"), t("settings.saveDialogHint")] : [],
      action: isRunning ? {
        testID: "calls-export-cancel",
        label: () => t("models.cancel"),
        disabled: state.cancelling,
        onPress: state.cancel,
      } : undefined,
      dismissible: !isRunning,
      dismissTestID: "calls-export-dismiss",
      dismissLabel: () => t("log.exportDismiss"),
      onDismiss: () => state.dismiss(),
      timeout: persistent ? null : DEFAULT_TOAST_TIMEOUT,
    });
  });

  cleanup(() => toast.clear(EXPORT_TOAST_ID));
}
