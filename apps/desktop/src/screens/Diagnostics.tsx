import type { Gateway } from "cursor-byok/native";
import { Text, View } from "nsh";
import { Button } from "nsh/base";
import { t } from "nsh/i18n";
import { createOperation } from "../ui/Operation";

export function createDiagnostics(gateway: Pick<Gateway, "saveDiagnostics" | "cancelDiagnostics">) {
  const operation = createOperation(
    () => gateway.saveDiagnostics({ title: t("diagnostics.saveTitle"), saveLabel: t("diagnostics.save") }),
    () => gateway.cancelDiagnostics(),
    result => result.cancelled,
  );
  return { ...operation, start: () => operation.start(undefined) };
}

export type DiagnosticsState = ReturnType<typeof createDiagnostics>;

export function Diagnostics(props: { state: DiagnosticsState }) {
  const message = () => {
    if (props.state.cancelFailed()) return t("diagnostics.cancelFailed");
    switch (props.state.status()) {
      case "running": return t(props.state.cancelling() ? "diagnostics.stopping" : "diagnostics.running");
      case "completed": return t("diagnostics.completed", { file: props.state.result()!.fileName });
      case "cancelled": return t("diagnostics.cancelled");
      case "failed": return t("diagnostics.failed");
      default: return "";
    }
  };
  const failed = () => props.state.status() === "failed" || props.state.cancelFailed();
  return (
    <View class="overflow-hidden rounded-[14px] border border-border bg-card">
      <View class="h-11 justify-center border-b border-border bg-muted/50 px-[18px]">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("diagnostics.title")}</Text>
      </View>
      <View class="gap-2 px-[18px] py-3.5">
        <Text class="text-[13px] text-muted-foreground">{t("diagnostics.scope")}</Text>
        <Text class="text-xs text-muted-foreground">{t("diagnostics.privacy")}</Text>
        <Text class="text-xs text-muted-foreground">{t("diagnostics.limits")}</Text>
        <Text class="text-xs text-muted-foreground">{t("settings.saveDialogHint")}</Text>
        <View class="flex-row flex-wrap items-center gap-2">
          <Button testID="diagnostics-save" accessibilityLabel={t("diagnostics.generate")}
            disabled={props.state.running()} onPress={props.state.start}
            class="h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs font-medium text-foreground">{t("diagnostics.generate")}</Text>
          </Button>
          <If when={props.state.running()}>
            <Button testID="diagnostics-cancel" accessibilityLabel={t("diagnostics.cancel")}
              disabled={props.state.cancelling()} onPress={props.state.cancel}
              class="h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs text-foreground">{t("diagnostics.cancel")}</Text>
            </Button>
          </If>
        </View>
        <If when={props.state.status() !== "idle"}>
          <Text testID="diagnostics-status" role={failed() ? "alert" : undefined} accessibilityLiveRegion="polite"
            class={failed() ? "text-xs text-destructive" : "text-xs text-foreground"}>{message()}</Text>
        </If>
      </View>
    </View>
  );
}
