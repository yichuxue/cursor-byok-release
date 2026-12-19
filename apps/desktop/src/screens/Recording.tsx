import { cleanup, effect, signal, Text, View } from "nsh";
import { Button, Dialog } from "nsh/base";
import { t } from "nsh/i18n";

export interface RecordingActions {
  load(): Promise<boolean>;
  disable(dialogOpen: () => boolean): Promise<boolean>;
}

type Phase = "waiting" | "loading" | "enabled" | "disabled" | "confirming" | "saving" | "loadFailed" | "saveFailed";
const buttonClass = "h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

export function Recording(props: { actions: RecordingActions; blocked: boolean }) {
  const phase = signal<Phase>("waiting");
  let active = true;
  cleanup(() => { active = false; });
  const saving = () => phase() === "saving";
  const dialogOpen = () => phase() === "confirming" || saving();
  const failed = () => phase() === "loadFailed" || phase() === "saveFailed";
  const refreshLabel = () => t(failed() ? "nav.retry" : "nav.refresh");
  const busy = () => props.blocked || phase() === "loading" || dialogOpen();
  const status = () => {
    const current = phase();
    if (current === "waiting") return t("recording.loading");
    if (current === "confirming") return t("recording.enabled");
    return t(`recording.${current}`);
  };

  async function refresh() {
    if (!active || busy()) return;
    phase.set("loading");
    try {
      const enabled = await props.actions.load();
      if (active) phase.set(enabled ? "enabled" : "disabled");
    } catch {
      if (active) phase.set("loadFailed");
    }
  }

  effect(() => {
    if (phase() === "waiting" && !props.blocked) void refresh();
  });

  function prepare() {
    if (active && !props.blocked && phase() === "enabled") phase.set("confirming");
  }

  function cancel() {
    if (active && phase() === "confirming") phase.set("enabled");
  }

  async function disable() {
    if (!active || props.blocked || phase() !== "confirming") return;
    phase.set("saving");
    try {
      const verified = await props.actions.disable(() => active && dialogOpen());
      if (active) phase.set(verified ? "disabled" : "saveFailed");
    } catch {
      if (active) phase.set("saveFailed");
    }
  }

  return (
    <View testID="recording-panel" class="rounded-[14px] border border-border bg-card">
      <View class="h-11 flex-row items-center justify-between gap-3 rounded-t-[14px] border-b border-border bg-muted/50 px-[18px]">
        <Text testID="recording-title" role="header" class="text-sm font-semibold text-foreground">{t("recording.title")}</Text>
        <Button testID="recording-refresh" accessibilityLabel={refreshLabel()} disabled={busy()} onPress={refresh} class={buttonClass}>
          <Text class="text-xs font-medium text-foreground">{refreshLabel()}</Text>
        </Button>
      </View>
      <View class="gap-2 px-[18px] py-3.5">
        <View class="flex-row items-center gap-4">
          <Text testID="recording-status" role={failed() ? "alert" : "text"} accessibilityLiveRegion="polite"
            class={failed() ? "min-w-0 flex-1 text-xs text-destructive" : "min-w-0 flex-1 text-xs text-foreground"}>{status()}</Text>
          <If when={phase() === "enabled" || dialogOpen()}>
            <Button testID="recording-disable" accessibilityLabel={t("recording.disable")} onPress={prepare} disabled={busy()} class={buttonClass}>
              <Text class="text-xs font-medium text-foreground">{t("recording.disable")}</Text>
            </Button>
          </If>
        </View>
        <Text testID="recording-history" role="text" class="text-xs text-muted-foreground">{t("recording.history", { preview: t("storage.preview") })}</Text>
      </View>
      <If when={dialogOpen()}>
        <Dialog testID="recording-dialog" role="alertdialog" accessibilityLabel={t("recording.question")} accessibilityDescription={t("recording.impact")}
          animation="fade" backdropTestID="recording-backdrop" backdropClass="bg-black/45" onOpenChange={cancel}
          closeOnEscape={!saving()} closeOnBackdropPress={!saving()} closeOnSwipe={false}
          class="m-auto w-[90%] max-w-[480px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
          <View class="gap-2 px-[18px] py-4">
            <Text role="header" class="text-sm font-semibold text-foreground">{t("recording.question")}</Text>
            <Text testID="recording-impact" class="text-[13px] text-foreground">{t("recording.impact")}</Text>
            <If when={saving()}>
              <Text testID="recording-saving" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("recording.saving")}</Text>
            </If>
          </View>
          <View class="flex-row justify-end gap-2 border-t border-border px-[18px] py-3">
            <Button testID="recording-cancel" disabled={saving()} onPress={cancel} class={buttonClass}>
              <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
            </Button>
            <Button testID="recording-confirm" accessibilityLabel={t("recording.confirm")} disabled={saving() || props.blocked} busy={saving()} onPress={disable}
              class="h-8 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-[13px] font-medium text-primary-foreground">{t("recording.confirm")}</Text>
            </Button>
          </View>
        </Dialog>
      </If>
    </View>
  );
}
