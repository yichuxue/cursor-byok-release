import type { AdvancedGateway, CaTrustInstallOutcome, Snapshot, TakeoverDiagnostic } from "../shell/GatewayTypes";
import { cleanup, effect, platform, Scroll, setColorScheme, signal, Storage, Text, untracked, View, type ViewRef } from "nsh";
import { Button, Radio, RadioGroup } from "nsh/base";
import { setLocale, t } from "nsh/i18n";
import { scrollbar } from "../ui/Scrollbar";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";
import { type UpdaterController, UpdaterSettingsCard } from "../shell/Updater";
import { AdvancedSettings } from "./AdvancedSettings";
import { isModelActive } from "./ChannelAccess";
import { LaunchAtLogin } from "./LaunchAtLogin";
import { preference } from "./Preferences";
import { RemoteSsh, type RemoteSshActions } from "./RemoteSsh";
import { caStateLabel, TakeoverDiagnosticDialog } from "./TakeoverDiagnosticDialog";

const system = { value: "system", label: () => t("settings.system") } as const;
const languages = [
  system,
  { value: "zh-CN", label: () => "简体中文" },
  { value: "en-US", label: () => "English" },
] as const;
const themes = [
  system,
  { value: "light", label: () => t("settings.light") },
  { value: "dark", label: () => t("settings.dark") },
] as const;
const startupChoices = [
  { value: "window", label: () => t("settings.startupWindow") },
  { value: "background", label: () => t("settings.startupBackground") },
] as const;
const contextPresets = [
  { value: "200k", label: "200K" },
  { value: "356k", label: "356K" },
  { value: "500k", label: "500K" },
  { value: "800k", label: "800K" },
  { value: "1m", label: "1M" },
] as const;

export const language = preference("language", languages, value => setLocale(value === "system" ? null : value), Storage);
export const theme = preference("theme", themes, setColorScheme, Storage);
export const startup = preference("startup", startupChoices, undefined, Storage);
const preferences = [language, theme, startup];

export async function restorePreferences() {
  await Promise.all(preferences.map(option => option.update()));
  return startup.current() === "background" && !preferences.some(option => option.failure());
}

export async function finishPreferenceWrites() {
  const writes = preferences.map(option => option.pendingWrite());
  if (!writes.some(Boolean)) return;
  let timeout: number | undefined;
  try {
    await Promise.race([
      Promise.allSettled(writes),
      new Promise<void>(resolve => { timeout = setTimeout(resolve, 1000); }),
    ]);
  } finally {
    clearTimeout(timeout);
  }
}

function PreferenceRow<Value extends string>(props: {
  title: string;
  preference: ReturnType<typeof preference<Value>>;
}) {
  const option = props.preference;
  const toast = useToast();
  const toastId = `settings-${option.name}-error`;
  effect(() => {
    const operation = option.failure();
    if (!operation) {
      toast.clear(toastId);
      return;
    }
    toast.show({
      id: toastId,
      testID: toastId,
      tone: "error",
      message: () => operation === "read" ? t("settings.preferenceReadFailed")
        : option.name === "startup" ? t("settings.startupWriteFailed") : t("settings.preferenceWriteFailed"),
      timeout: null,
      action: {
        testID: `settings-${option.name}-retry`,
        label: () => t("nav.retry"),
        accessibilityLabel: () => t("nav.retry"),
        accessibilityHint: () => props.title,
        disabled: option.busy,
        busy: option.busy,
        onPress: () => void option.retry(),
      },
    });
  });
  cleanup(() => toast.clear(toastId));

  return (
    <View class="flex-row flex-wrap items-center justify-between gap-5 px-[18px] py-3.5">
      <Text class="text-[13px] font-semibold text-foreground">{props.title}</Text>
      <RadioGroup axis="horizontal" accessibilityLabel={props.title} style={{ userSelect: "none" }}
        class="flex-row gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5">
        <Each of={option.choices}>
          {item => {
            const active = () => option.current() === item().value;
            return (
              <Radio
                testID={`settings-${option.name}-${item().value}`}
                checked={active()}
                accessibilityLabel={item().label()}
                onChange={({ checked }) => { if (checked) void option.update(item().value); }}
                class={`group h-6 items-center justify-center rounded-[7px] border px-[9px] transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-50 ${
                  active()
                    ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
                    : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.07] active:bg-foreground/[0.12]"
                }`}
              >
                <Text class={`text-xs font-medium transition-colors duration-150 ${
                  active() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
                }`}>
                  {item().label()}
                </Text>
              </Radio>
            );
          }}
        </Each>
      </RadioGroup>
    </View>
  );
}

function proxyHint(data: Snapshot) {
  switch (data.cursorProxy.caState) {
    case "ready": return t(data.cursorEnabled ? "cursorProxy.readyOnHint" : "cursorProxy.readyOffHint");
    case "untrusted": return t("cursorProxy.untrustedHint");
    case "invalid": return t("cursorProxy.invalidHint");
    default: return t("cursorProxy.missingHint");
  }
}

function CaCommand(props: { command: string; disabled: boolean }) {
  const selected = signal(false);
  let area: ViewRef;
  return (
    <View class="gap-1.5 rounded-lg border border-border bg-muted/50 px-3 py-2">
      <View selectable ref={view => { area = view; }} onSelectionChange={({ text }) => selected.set(text === props.command)}>
        <Text testID="cursor-ca-command" accessibilityLabel={props.command} class="font-mono text-xs text-foreground">{props.command}</Text>
      </View>
      <View class="flex-row flex-wrap items-center gap-2">
        <Button testID="cursor-ca-copy" accessibilityLabel={t("cursorProxy.selectCommand")} selected={selected()} disabled={props.disabled}
          onPress={() => area.selectAll()}
          class={`h-7 cursor-pointer justify-center rounded-lg px-2 transition-colors duration-150 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
            selected() ? "bg-accent" : "hover:bg-foreground/[0.10] active:bg-foreground/[0.16]"
          }`}>
          <Text class="text-xs font-medium text-primary">{t("cursorProxy.selectCommand")}</Text>
        </Button>
        <If when={selected()}>
          <Text testID="cursor-ca-copy-hint" role="text" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">
            {t("cursorProxy.commandShortcut", { shortcut: platform.os === "macos" ? "⌘C" : "Ctrl+C" })}
          </Text>
        </If>
      </View>
    </View>
  );
}

function formatCheckTime(date: Date) {
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function createTakeoverDiagnostic(
  data: () => Snapshot | undefined,
  onProxyTab: () => boolean,
  diagnoseTakeover: () => (() => Promise<TakeoverDiagnostic>) | undefined,
) {
  const toast = useToast();
  let active = true;
  let diagnoseSeq = 0;
  const diagnosing = signal(false);
  const diagnostic = signal<{ report: TakeoverDiagnostic; checkedAt: string } | null>(null);

  function close() {
    diagnoseSeq++;
    diagnosing.set(false);
    diagnostic.set(null);
  }

  async function run() {
    const diagnose = diagnoseTakeover();
    if (!diagnose || diagnosing()) return;
    const liveCaAtStart = data()?.cursorProxy.caState;
    const seq = ++diagnoseSeq;
    diagnosing.set(true);
    toast.clear("cursor-takeover-diagnostic-error");
    try {
      const result = await diagnose();
      if (!active || seq !== diagnoseSeq) return;
      const liveCaNow = data()?.cursorProxy.caState;
      if (liveCaNow && liveCaNow !== liveCaAtStart && result.caState !== liveCaNow) {
        return;
      }
      diagnostic.set({ report: result, checkedAt: formatCheckTime(new Date()) });
    } catch {
      if (!active || seq !== diagnoseSeq) return;
      diagnostic.set(null);
      toast.show({
        id: "cursor-takeover-diagnostic-error",
        testID: "cursor-takeover-diagnostic-error",
        tone: "error",
        message: () => t("cursorProxy.diagnoseFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } finally {
      if (active && seq === diagnoseSeq) diagnosing.set(false);
    }
  }

  let prevLiveKey: string | undefined;
  let prevEnabled: boolean | undefined;
  effect(() => {
    const currentData = data();
    if (!onProxyTab() || !currentData) {
      prevLiveKey = undefined;
      prevEnabled = undefined;
      untracked(() => {
        close();
        toast.clear("cursor-takeover-diagnostic-error");
      });
      return;
    }
    const enabled = currentData.cursorEnabled;
    const ca = currentData.cursorProxy.caState;
    const proxyUrl = currentData.cursorProxy.proxyUrl ?? null;
    const settingsApplied = currentData.cursorProxy.settingsApplied;
    const liveKey = `${enabled}|${ca}|${proxyUrl ?? ""}|${settingsApplied}`;
    const changed = prevLiveKey !== undefined && prevLiveKey !== liveKey;
    const enabledChanged = prevEnabled !== undefined && prevEnabled !== enabled;
    prevLiveKey = liveKey;
    prevEnabled = enabled;
    if (!changed) return;

    untracked(() => {
      const current = diagnostic()?.report ?? null;
      const disagrees = current !== null && (
        current.proxyRunning !== (enabled && !!proxyUrl)
        || current.caState !== ca
        || (current.proxyUrl ?? null) !== proxyUrl
        || current.settingsApplied !== settingsApplied
      );
      if (disagrees || (enabledChanged && diagnosing())) {
        close();
      }
      toast.clear("cursor-takeover-diagnostic-error");
    });
  });

  cleanup(() => {
    active = false;
    toast.clear("cursor-takeover-diagnostic-error");
  });

  return { diagnosing, diagnostic, run, close };
}

function caInstallFeedbackMessage(outcome: CaTrustInstallOutcome) {
  switch (outcome) {
    case "trusted": return t("cursorProxy.caInstallTrusted");
    case "cancelled": return t("cursorProxy.caInstallCancelled");
    case "unavailable": return t("cursorProxy.caInstallUnavailable");
    case "failed": return t("cursorProxy.caInstallFailed");
  }
}

function caInstallFeedbackClass(outcome: CaTrustInstallOutcome) {
  switch (outcome) {
    case "trusted": return "text-xs font-medium text-primary";
    case "failed": return "text-xs font-medium text-destructive";
    case "cancelled":
    case "unavailable":
      return "text-xs font-medium text-chart-output";
  }
}

function CursorIntegration(props: {
  data: Snapshot;
  caRequired: number;
  blocked: boolean;
  caInstalling: boolean;
  installCaTrust: () => Promise<CaTrustInstallOutcome>;
  onRecheckCa: () => void;
  diagnosing: boolean;
  onDiagnose?: () => void;
  onCaAlertShown?: () => void;
}) {
  const toast = useToast();
  let card: ViewRef | undefined;
  let mounted = true;
  const installFeedback = signal<CaTrustInstallOutcome | null>(null);
  const manualOpen = signal(false);
  const caState = () => props.data.cursorProxy.caState;
  const needsTrust = () => caState() !== "ready";
  const canRecheckCa = () => caState() === "untrusted" || caState() === "ready";
  const installCommand = () => caState() !== "ready" && props.data.cursorProxy.caInstallCommand
    ? props.data.cursorProxy.caInstallCommand : undefined;
  const observedCount = () => props.data.cursorProxy.observedRequests ?? (props.data.editorInferenceObserved ? 1 : 0);

  async function handleInstallCa() {
    if (props.blocked || props.caInstalling) return;
    installFeedback.set(null);
    const outcome = await props.installCaTrust();
    if (!mounted) return;
    installFeedback.set(outcome);
    manualOpen.set(outcome !== "trusted");
  }

  let prevCaState: string | undefined;
  effect(() => {
    const current = caState();
    const changed = prevCaState !== undefined && prevCaState !== current;
    prevCaState = current;
    if (current === "ready") {
      toast.clear("cursor-ca-required");
      manualOpen.set(false);
      if (installFeedback() && installFeedback() !== "trusted") {
        installFeedback.set(null);
      }
      return;
    }
    if (changed && installFeedback() === "trusted") {
      installFeedback.set(null);
    }
    if (props.caRequired > 0) {
      card?.reveal({ vertical: "nearest", animated: false });
      toast.show({
        id: "cursor-ca-required",
        testID: "cursor-ca-required",
        tone: "error",
        message: () => t("cursorProxy.requireTrust"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      props.onCaAlertShown?.();
    }
  });
  cleanup(() => {
    mounted = false;
    toast.clear("cursor-ca-required");
  });
  return (
    <View ref={view => { card = view; }} testID="cursor-proxy-card" class="overflow-hidden rounded-[14px] border border-border bg-card">
      <View selectable class="h-11 flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px]">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("cursorProxy.title")}</Text>
        <View class="flex-row items-center gap-2.5">
          <Text testID="cursor-ca-state" role="text" accessibilityLiveRegion="polite"
            class={caState() === "ready" ? "text-xs font-medium text-primary"
              : caState() === "untrusted" || caState() === "invalid" ? "text-xs font-medium text-destructive" : "text-xs text-muted-foreground"}>
            {caStateLabel(caState())}
          </Text>
          <If when={props.onDiagnose}>
            {diagnose => (
              <Button
                testID="cursor-takeover-check"
                style={{ userSelect: "none" }}
                disabled={props.blocked || props.diagnosing}
                accessibilityLabel={props.diagnosing ? t("cursorProxy.diagnosing") : t("cursorProxy.diagnose")}
                onPress={diagnose()}
                class="h-7 shrink-0 cursor-pointer justify-center rounded-lg border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
              >
                <Text class="text-xs font-medium text-foreground">
                  {props.diagnosing ? t("cursorProxy.diagnosing") : t("cursorProxy.diagnose")}
                </Text>
              </Button>
            )}
          </If>
        </View>
      </View>
      <View class="gap-2.5 px-[18px] py-3.5">
        <View selectable>
          <Text testID="cursor-proxy-hint" role="text" class="text-[13px] text-muted-foreground">{proxyHint(props.data)}</Text>
        </View>
        <View style={{ userSelect: "none" }} class="flex-row flex-wrap items-center gap-2">
          <If when={needsTrust()}>
            <Button
              testID="cursor-ca-install"
              disabled={props.blocked || props.caInstalling}
              onPress={() => void handleInstallCa()}
              accessibilityLabel={props.caInstalling ? t("cursorProxy.installingCa") : t("cursorProxy.installTrustCa")}
              class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-3 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="text-xs font-medium text-primary-foreground">
                {props.caInstalling ? t("cursorProxy.installingCa") : t("cursorProxy.installTrustCa")}
              </Text>
            </Button>
          </If>
          <If when={canRecheckCa()}>
            <Button
              testID="cursor-ca-recheck"
              disabled={props.blocked || props.caInstalling}
              onPress={props.onRecheckCa}
              accessibilityLabel={t("cursorProxy.recheckCa")}
              class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="text-xs font-medium text-foreground">{t("cursorProxy.recheckCa")}</Text>
            </Button>
          </If>
          <If when={installCommand()}>
            <Button
              testID="cursor-ca-manual-toggle"
              disabled={props.blocked}
              onPress={() => manualOpen.update(open => !open)}
              accessibilityLabel={manualOpen() ? t("cursorProxy.hideManualCommand") : t("cursorProxy.showManualCommand")}
              class="h-8 shrink-0 cursor-pointer justify-center rounded-lg px-2.5 transition-colors duration-150 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="text-xs font-medium text-muted-foreground">
                {manualOpen() ? t("cursorProxy.hideManualCommand") : t("cursorProxy.showManualCommand")}
              </Text>
            </Button>
          </If>
        </View>
        <If when={installFeedback()}>
          {outcome => (
            <View selectable>
              <Text
                testID="cursor-ca-install-feedback"
                role={outcome() === "failed" ? "alert" : "text"}
                accessibilityLiveRegion="polite"
                class={caInstallFeedbackClass(outcome())}
              >
                {caInstallFeedbackMessage(outcome())}
              </Text>
            </View>
          )}
        </If>
        <If when={manualOpen() ? installCommand() : undefined}>
          {command => <CaCommand command={command()} disabled={props.blocked} />}
        </If>
        <If when={props.data.cursorProxy.proxyUrl ? props.data.cursorProxy : undefined}>
          {proxy => (
            <View class="gap-1.5 border-t border-border pt-2">
              <View class="flex-row flex-wrap items-center justify-between gap-2">
                <View class="flex-row items-center gap-2">
                  <Text class="text-xs text-muted-foreground">{t("cursorProxy.proxyUrl")}</Text>
                  <View selectable>
                    <Text testID="cursor-proxy-url" accessibilityLabel={proxy().proxyUrl!} class="font-mono text-xs font-medium text-foreground">
                      {proxy().proxyUrl}
                    </Text>
                  </View>
                </View>
                <Text testID="cursor-settings-applied" role="text"
                  class={proxy().settingsApplied ? "text-xs font-medium text-primary" : "text-xs text-muted-foreground"}>
                  {t(proxy().settingsApplied ? "cursorProxy.settingsApplied" : "cursorProxy.settingsPending")}
                </Text>
              </View>
              <Text testID="cursor-observed-traffic" role="text"
                class={observedCount() > 0 ? "text-xs font-medium text-primary" : "text-xs text-muted-foreground"}>
                {observedCount() > 0
                  ? t("cursorProxy.observedTraffic", { count: String(observedCount()) })
                  : t("cursorProxy.noObservedTraffic")}
              </Text>
            </View>
          )}
        </If>
      </View>
    </View>
  );
}

function DefaultContext(props: {
  value: string;
  blocked: boolean;
  select: (preset: string) => void;
}) {
  const current = () => {
    const normalized = props.value.trim().toLowerCase();
    return contextPresets.some(item => item.value === normalized) ? normalized : "200k";
  };
  return (
    <View selectable testID="default-context-panel" class="gap-2 rounded-[14px] border border-border bg-card px-[18px] py-3.5">
      <View class="flex-row flex-wrap items-center justify-between gap-4">
        <Text role="header" class="text-[13px] font-semibold text-foreground">{t("settings.defaultContext")}</Text>
        <RadioGroup axis="horizontal" accessibilityLabel={t("settings.defaultContext")} style={{ userSelect: "none" }}
          class="flex-row gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5">
          <Each of={contextPresets}>{item => {
            const active = () => current() === item().value;
            return (
              <Radio
                testID={`settings-context-${item().value}`}
                checked={active()}
                disabled={props.blocked}
                accessibilityLabel={item().label}
                onChange={({ checked }) => { if (checked && !active() && !props.blocked) props.select(item().value); }}
                class={`group h-6 items-center justify-center rounded-[7px] border px-[9px] transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-50 ${
                  active()
                    ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
                    : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.07] active:bg-foreground/[0.12]"
                }`}
              >
                <Text class={`font-mono text-xs font-medium transition-colors duration-150 ${
                  active() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
                }`}>{item().label}</Text>
              </Radio>
            );
          }}</Each>
        </RadioGroup>
      </View>
      <Text testID="default-context-hint" class="text-xs text-muted-foreground">{t("settings.defaultContextHint")}</Text>
    </View>
  );
}

const settingsTabs = [
  { id: "general", label: () => t("settings.tabGeneral") },
  { id: "proxy", label: () => t("settings.tabProxy") },
  { id: "models", label: () => t("settings.tabModels") },
  { id: "tools", label: () => t("settings.tabTools") },
  { id: "data", label: () => t("settings.tabData") },
] as const;

export type SettingsTab = (typeof settingsTabs)[number]["id"];

function SettingsSidebar(props: {
  current: SettingsTab;
  select: (tab: SettingsTab) => void;
}) {
  return (
    <View class="w-[152px] shrink-0 self-start rounded-[14px] border border-border bg-card p-1.5">
      <RadioGroup
        testID="settings-tabs"
        axis="vertical"
        accessibilityLabel={t("settings.tabGroup")}
        style={{ userSelect: "none" }}
        class="gap-1"
      >
        <Each of={settingsTabs}>
          {item => {
            const active = () => props.current === item().id;
            return (
              <Radio
                testID={`settings-tab-${item().id}`}
                checked={active()}
                accessibilityLabel={item().label()}
                onChange={({ checked }) => { if (checked) props.select(item().id); }}
                class={`group h-9 flex-row items-center gap-2 rounded-[9px] border px-2.5 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary ${
                  active()
                    ? "cursor-default border-foreground/[0.12] bg-selected shadow-sm"
                    : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.06] active:bg-foreground/[0.10]"
                }`}
              >
                <View class={`h-3.5 w-[3px] shrink-0 rounded-full transition-colors duration-150 ${active() ? "bg-primary" : "bg-transparent"}`} />
                <Text class={`min-w-0 flex-1 truncate text-[13px] font-medium transition-colors duration-150 ${
                  active() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
                }`}>
                  {item().label()}
                </Text>
              </Radio>
            );
          }}
        </Each>
      </RadioGroup>
    </View>
  );
}

export function Settings(props: {
  tab: SettingsTab;
  selectTab: (tab: SettingsTab) => void;
  snapshot: () => Snapshot | undefined;
  blocked: boolean;
  remoteSsh: RemoteSshActions;
  setDefaultContextWindow: (preset: string) => void;
  caRequired: number;
  onCaAlertShown?: () => void;
  installCaTrust: () => Promise<CaTrustInstallOutcome>;
  caInstalling: boolean;
  onRecheckCa: () => void;
  diagnoseTakeover?: () => Promise<TakeoverDiagnostic>;
  updater: UpdaterController;
  advanced?: AdvancedGateway;
  refreshTick?: number;
  onAdvancedMutated?: () => void;
}) {
  const activeModels = () => {
    const data = props.snapshot();
    if (!data) return [];
    return data.models.filter(row => isModelActive(row, data.channels));
  };
  const agentsWindowRestartHint = signal(false);
  const takeoverDiagnostic = createTakeoverDiagnostic(
    () => props.snapshot(),
    () => props.tab === "proxy",
    () => props.diagnoseTakeover,
  );
  return (
    <>
      <View class="min-h-0 flex-1 flex-row gap-4">
        <SettingsSidebar current={props.tab} select={props.selectTab} />
        <Scroll testID="settings-scroll" scrollbar={scrollbar(t("nav.settings"))} class="-mr-3 min-h-0 flex-1" contentClass="gap-4 pb-4 pr-3">
          <If when={props.tab === "general"}>
            <View selectable class="rounded-[14px] border border-border bg-card">
              <PreferenceRow title={t("settings.language")} preference={language} />
              <View class="h-px bg-border" />
              <PreferenceRow title={t("settings.theme")} preference={theme} />
              <View class="h-px bg-border" />
              <PreferenceRow title={t("settings.startup")} preference={startup} />
              <Text testID="settings-startup-hint" role="text" class="px-[18px] pb-3.5 text-xs text-muted-foreground">
                {t("settings.startupHint")}
              </Text>
            </View>
            <LaunchAtLogin />
            <UpdaterSettingsCard updater={props.updater} />
          </If>
          <If when={props.tab === "proxy"}>
            <If when={props.snapshot()}>
              {data => (
                <CursorIntegration data={data()} caRequired={props.caRequired} blocked={props.blocked}
                  caInstalling={props.caInstalling}
                  installCaTrust={props.installCaTrust}
                  onRecheckCa={props.onRecheckCa}
                  diagnosing={takeoverDiagnostic.diagnosing()}
                  onDiagnose={props.diagnoseTakeover ? () => void takeoverDiagnostic.run() : undefined}
                  onCaAlertShown={props.onCaAlertShown} />
              )}
            </If>
            <If when={props.advanced}>
              {advanced => (
                <AdvancedSettings
                  advanced={advanced()}
                  models={activeModels()}
                  blocked={props.blocked}
                  section="proxy"
                  caState={props.snapshot()?.cursorProxy.caState ?? null}
                  refreshTick={props.refreshTick}
                  onMutated={props.onAdvancedMutated}
                />
              )}
            </If>
            <If when={props.snapshot()}>
              {data => (
                <RemoteSsh
                  proxyUrl={data().cursorProxy.proxyUrl}
                  caState={data().cursorProxy.caState}
                  blocked={props.blocked}
                  actions={props.remoteSsh}
                />
              )}
            </If>
          </If>
          <If when={props.tab === "models"}>
            <If when={props.snapshot()}>
              {data => (
                <DefaultContext value={data().defaultContextWindow} blocked={props.blocked} select={props.setDefaultContextWindow} />
              )}
            </If>
            <If when={props.advanced}>
              {advanced => (
                <AdvancedSettings
                  advanced={advanced()}
                  models={activeModels()}
                  blocked={props.blocked}
                  section="models"
                  caState={props.snapshot()?.cursorProxy.caState ?? null}
                  refreshTick={props.refreshTick}
                  onMutated={props.onAdvancedMutated}
                  agentsWindowRestartHint={agentsWindowRestartHint()}
                  onAgentsWindowRestartHint={agentsWindowRestartHint.set}
                />
              )}
            </If>
          </If>
          <If when={props.tab === "tools"}>
            <If when={props.advanced}>
              {advanced => (
                <AdvancedSettings
                  advanced={advanced()}
                  models={activeModels()}
                  blocked={props.blocked}
                  section="tools"
                  caState={props.snapshot()?.cursorProxy.caState ?? null}
                  refreshTick={props.refreshTick}
                  onMutated={props.onAdvancedMutated}
                />
              )}
            </If>
          </If>
          <If when={props.tab === "data"}>
            <If when={props.advanced}>
              {advanced => (
                <AdvancedSettings
                  advanced={advanced()}
                  models={activeModels()}
                  blocked={props.blocked}
                  section="data"
                  caState={props.snapshot()?.cursorProxy.caState ?? null}
                  refreshTick={props.refreshTick}
                  onMutated={props.onAdvancedMutated}
                />
              )}
            </If>
          </If>
        </Scroll>
      </View>
      <If when={props.tab === "proxy" ? takeoverDiagnostic.diagnostic() : null}>
        {entry => (
          <TakeoverDiagnosticDialog
            diagnostic={entry().report}
            checkedAt={entry().checkedAt}
            blocked={props.blocked}
            diagnosing={takeoverDiagnostic.diagnosing()}
            recheck={() => takeoverDiagnostic.run()}
            close={takeoverDiagnostic.close}
            advanced={props.advanced}
            onMutated={props.onAdvancedMutated}
            openModelsTab={props.advanced ? () => props.selectTab("models") : undefined}
          />
        )}
      </If>
    </>
  );
}
