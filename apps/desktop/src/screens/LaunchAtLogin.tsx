import { appInfo, cleanup, signal, Text, View } from "nsh";
import { Button, Switch } from "nsh/base";
import { Application } from "nsh/desktop";
import { t } from "nsh/i18n";
import { isInstalledBuild } from "../shell/Build";

type LoginState = {
  enabled?: boolean;
  phase: "development" | "loading" | "saving" | "pending" | "failed" | "ready";
};

export function createLoginItem(system: Pick<typeof Application, "launchAtLogin" | "setLaunchAtLogin">) {
  let writing: Promise<LoginState> | undefined;
  let awaitingApproval = false;
  let revision = 0;

  async function check(requested?: boolean): Promise<LoginState> {
    const current = ++revision;
    let failed = false;
    if (requested !== undefined) {
      try {
        await system.setLaunchAtLogin(requested);
        awaitingApproval = requested;
      } catch {
        failed = true;
      }
    }
    try {
      const enabled = await system.launchAtLogin();
      if (enabled && current === revision) awaitingApproval = false;
      if (failed || (requested === false && enabled)) return { enabled, phase: "failed" };
      return { enabled, phase: awaitingApproval && !enabled ? "pending" : "ready" };
    } catch {
      return { phase: "failed" };
    }
  }

  return {
    writing: () => !!writing,
    read: () => writing ?? check(),
    change: (enabled: boolean) => writing ??= check(enabled).finally(() => { writing = undefined; }),
    dismiss: () => { awaitingApproval = false; },
  };
}

const installed = isInstalledBuild(appInfo()) ? createLoginItem(Application) : undefined;

export function LaunchAtLogin(props: { item?: ReturnType<typeof createLoginItem> }) {
  const item = props.item ?? installed;
  const state = signal<LoginState>({ phase: !item ? "development" : item.writing() ? "saving" : "loading" });
  const busy = () => state().phase === "loading" || state().phase === "saving";
  const blocked = () => busy() || state().phase === "pending";
  const failed = () => state().phase === "failed";
  const refreshLabel = () => t(failed() ? "nav.retry" : "nav.refresh");
  const message = () => {
    switch (state().phase) {
      case "development": return t("settings.loginDevelopment");
      case "loading": return t("settings.loginLoading");
      case "saving": return t("settings.loginSaving");
      case "pending": return t("settings.loginPending");
      case "failed": return t("settings.loginFailed");
      case "ready": return "";
    }
  };

  let active = true;
  cleanup(() => { active = false; });
  function apply(next: LoginState) {
    if (active) state.set(next);
  }
  if (item) void item.read().then(apply);

  function refresh() {
    if (!active || !item || busy()) return;
    state.set({ enabled: state().enabled, phase: "loading" });
    void item.read().then(apply);
  }

  function change(enabled: boolean) {
    const current = state();
    if (!active || !item || blocked() || current.enabled === undefined || current.enabled === enabled) return;
    state.set({ enabled: current.enabled, phase: "saving" });
    void item.change(enabled).then(apply);
  }

  function dismiss() {
    if (!active || !item || state().phase !== "pending") return;
    item.dismiss();
    state.set({ enabled: false, phase: "ready" });
  }

  return (
    <View testID="login-panel" class="flex-row items-center gap-4 rounded-[14px] border border-border bg-card px-[18px] py-3.5">
      <View class="min-w-0 flex-1 gap-1">
        <Text testID="login-title" role="header" class="text-[13px] font-semibold text-foreground">{t("settings.launchAtLogin")}</Text>
        <If when={message()}>
          <Text testID="login-status" role={failed() ? "alert" : "text"} accessibilityLiveRegion="polite"
            class={failed() ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{message()}</Text>
        </If>
      </View>
      <If when={!!item}>
        <If when={state().phase === "pending"}>
          <Button testID="login-dismiss" accessibilityLabel={t("settings.loginDismiss")} onPress={dismiss}
            class="h-8 shrink-0 justify-center rounded-lg px-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs font-medium text-foreground">{t("settings.loginDismiss")}</Text>
          </Button>
        </If>
        <Button testID="login-refresh" accessibilityLabel={refreshLabel()} disabled={busy()} onPress={refresh}
          class="h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-xs font-medium text-foreground">{refreshLabel()}</Text>
        </Button>
        <If when={state().enabled !== undefined}>
          <Switch testID="login-toggle" checked={state().enabled} disabled={blocked()} onChange={({ checked }) => change(checked)}
            accessibilityLabel={t("settings.launchAtLogin")} accessibilityHint={message()} hitSlop={5}
            class="rounded-full disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            trackClass="h-5 w-9 rounded-full bg-muted-foreground p-0.5 checked:bg-action"
            thumbClass="size-4 rounded-full bg-white checked:translate-x-4" />
        </If>
      </If>
    </View>
  );
}
