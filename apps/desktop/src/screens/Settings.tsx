import type { AdvancedGateway, Snapshot, TakeoverDiagnostic } from "../shell/GatewayTypes";
import { cleanup, effect, platform, Scroll, setColorScheme, signal, Storage, Text, untracked, View, type ViewRef } from "nsh";
import { Button, Radio, RadioGroup } from "nsh/base";
import { setLocale, t } from "nsh/i18n";
import { scrollbar } from "../ui/Scrollbar";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";
import { type UpdaterController, UpdaterSettingsCard } from "../shell/Updater";
import { AdvancedSettings } from "./AdvancedSettings";
import { LaunchAtLogin } from "./LaunchAtLogin";
import { preference } from "./Preferences";
import { RemoteSsh, type RemoteSshActions } from "./RemoteSsh";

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

function caStateLabel(caState: string) {
  switch (caState) {
    case "ready": return t("cursorProxy.caReady");
    case "untrusted": return t("cursorProxy.caUntrusted");
    case "invalid": return t("cursorProxy.caInvalid");
    default: return t("cursorProxy.caMissing");
  }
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

type DiagTone = "ok" | "warn" | "fail" | "muted";

function DiagnosticRow(props: { id: string; label: string; value: string; tone: DiagTone; detail?: string | null }) {
  const toneClass = () => {
    switch (props.tone) {
      case "ok": return "text-primary";
      case "fail": return "text-destructive";
      case "warn": return "text-chart-output";
      default: return "text-muted-foreground";
    }
  };
  return (
    <View testID={`cursor-diag-${props.id}`} class="gap-0.5">
      <View class="flex-row items-center justify-between gap-2">
        <Text class="text-xs text-muted-foreground">{props.label}</Text>
        <Text testID={`cursor-diag-${props.id}-status`} class={`text-xs font-medium ${toneClass()}`}>{props.value}</Text>
      </View>
      <If when={props.detail}>
        {detail => <Text testID={`cursor-diag-${props.id}-detail`} class="font-mono text-[11px] text-muted-foreground">{detail()}</Text>}
      </If>
    </View>
  );
}

function CursorIntegration(props: {
  data: Snapshot;
  caRequired: number;
  blocked: boolean;
  initializeCa: () => void;
  diagnoseTakeover?: () => Promise<TakeoverDiagnostic>;
  onCaAlertShown?: () => void;
}) {
  const toast = useToast();
  let card: ViewRef | undefined;
  let active = true;
  let diagnoseSeq = 0;
  const diagnosing = signal(false);
  const diagnostic = signal<TakeoverDiagnostic | null>(null);
  const diagnosticError = signal(false);
  const caState = () => props.data.cursorProxy.caState;
  const needsInit = () => caState() === "missing" || caState() === "invalid";
  const installCommand = () => caState() !== "ready" && props.data.cursorProxy.caInstallCommand
    ? props.data.cursorProxy.caInstallCommand : undefined;
  const observedCount = () => props.data.cursorProxy.observedRequests ?? (props.data.editorInferenceObserved ? 1 : 0);

  async function runDiagnose() {
    if (!props.diagnoseTakeover || diagnosing()) return;
    const seq = ++diagnoseSeq;
    diagnosing.set(true);
    diagnosticError.set(false);
    try {
      const result = await props.diagnoseTakeover();
      if (!active || seq !== diagnoseSeq) return;
      diagnostic.set(result);
    } catch {
      if (!active || seq !== diagnoseSeq) return;
      diagnostic.set(null);
      diagnosticError.set(true);
    } finally {
      if (active && seq === diagnoseSeq) diagnosing.set(false);
    }
  }

  let prevLiveKey: string | undefined;
  effect(() => {
    const enabled = props.data.cursorEnabled;
    const ca = caState();
    const proxyUrl = props.data.cursorProxy.proxyUrl ?? null;
    const settingsApplied = props.data.cursorProxy.settingsApplied;
    const liveKey = `${enabled}|${ca}|${proxyUrl ?? ""}|${settingsApplied}`;
    const changed = prevLiveKey !== undefined && prevLiveKey !== liveKey;
    prevLiveKey = liveKey;
    if (!changed) return;

    untracked(() => {
      const current = diagnostic();
      const disagrees = current !== null && (
        current.proxyRunning !== (enabled && !!proxyUrl)
        || current.caState !== ca
        || (current.proxyUrl ?? null) !== proxyUrl
        || current.settingsApplied !== settingsApplied
      );
      if (disagrees || (!enabled && diagnosing()) || diagnosticError()) {
        diagnoseSeq++;
        diagnosing.set(false);
        diagnostic.set(null);
        diagnosticError.set(false);
      }
    });
  });

  effect(() => {
    if (caState() === "ready") {
      toast.clear("cursor-ca-required");
      return;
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
    active = false;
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
          <If when={props.diagnoseTakeover}>
            <Button
              testID="cursor-takeover-check"
              style={{ userSelect: "none" }}
              disabled={props.blocked || diagnosing()}
              accessibilityLabel={diagnosing() ? t("cursorProxy.diagnosing") : t("cursorProxy.diagnose")}
              onPress={() => void runDiagnose()}
              class="h-7 shrink-0 cursor-pointer justify-center rounded-lg border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="text-xs font-medium text-foreground">
                {diagnosing() ? t("cursorProxy.diagnosing") : t("cursorProxy.diagnose")}
              </Text>
            </Button>
          </If>
        </View>
      </View>
      <View class="gap-2.5 px-[18px] py-3.5">
        <View selectable class="flex-row items-center justify-between gap-3">
          <Text testID="cursor-proxy-hint" role="text" class="min-w-0 flex-1 text-[13px] text-muted-foreground">{proxyHint(props.data)}</Text>
          <If when={needsInit()}>
            <Button testID="cursor-ca-init" style={{ userSelect: "none" }} disabled={props.blocked} onPress={props.initializeCa}
              accessibilityLabel={t("cursorProxy.initializeCa")}
              class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-foreground">{t("cursorProxy.initializeCa")}</Text>
            </Button>
          </If>
        </View>
        <If when={installCommand()}>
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
        <If when={diagnosticError()}>
          <Text testID="cursor-takeover-diagnostic-error" role="text" accessibilityLiveRegion="polite" class="text-xs text-destructive">
            {t("cursorProxy.diagnoseFailed")}
          </Text>
        </If>
        <If when={diagnostic()}>
          {diag => {
            const d = diag;
            const agentsTone = (): DiagTone => {
              switch (d().agentsWindowState) {
                case "enabled": return "ok";
                case "notFound": return "muted";
                case "unreadable": return "fail";
                case "disabled":
                case "outdated":
                  return "warn";
              }
            };
            const agentsValue = () => {
              switch (d().agentsWindowState) {
                case "enabled": return t("cursorProxy.diagPass");
                case "notFound": return t("cursorProxy.diagOptional");
                case "outdated": return t("advanced.agentsWindowOutdated");
                case "unreadable": return t("advanced.agentsWindowUnreadable");
                case "disabled": return t("cursorProxy.diagWarn");
              }
            };
            return (
              <View selectable testID="cursor-takeover-diagnostic" class="gap-1.5 rounded-lg border border-border bg-muted/40 px-3 py-2.5">
                <DiagnosticRow
                  id="ca"
                  label={t("cursorProxy.diagCa")}
                  value={caStateLabel(d().caState)}
                  tone={d().caState === "ready" ? "ok" : "fail"}
                />
                <DiagnosticRow
                  id="proxy"
                  label={t("cursorProxy.diagProxy")}
                  value={d().proxyRunning ? t("cursorProxy.diagPass") : t("cursorProxy.diagFail")}
                  tone={d().proxyRunning ? "ok" : "fail"}
                  detail={d().proxyUrl}
                />
                <DiagnosticRow
                  id="settings"
                  label={t("cursorProxy.diagSettings")}
                  value={t(d().settingsApplied ? "cursorProxy.settingsApplied" : "cursorProxy.settingsPending")}
                  tone={d().settingsApplied ? "ok" : "warn"}
                />
                <DiagnosticRow
                  id="backend"
                  label={t("cursorProxy.diagBackend")}
                  value={d().backendAttached ? t("cursorProxy.diagPass") : t("cursorProxy.diagFail")}
                  tone={d().backendAttached ? "ok" : "fail"}
                />
                <DiagnosticRow
                  id="roundtrip"
                  label={t("cursorProxy.diagRoundtrip")}
                  value={d().proxyRoundtripOk
                    ? t("cursorProxy.diagRoundtripOk", { ms: String(d().proxyRoundtripMs ?? 0) })
                    : t("cursorProxy.diagFail")}
                  tone={d().proxyRoundtripOk ? "ok" : "fail"}
                  detail={d().proxyRoundtripOk || !d().proxyRunning ? null : d().proxyRoundtripError}
                />
                <DiagnosticRow
                  id="traffic"
                  label={t("cursorProxy.diagTraffic")}
                  value={d().observedRequests > 0
                    ? t("cursorProxy.diagTrafficCount", { count: String(d().observedRequests) })
                    : t("cursorProxy.diagWarn")}
                  tone={d().observedRequests > 0 ? "ok" : "warn"}
                  detail={d().observedRequests > 0 ? d().lastObservedPath : t("cursorProxy.diagTrafficEmpty")}
                />
                <DiagnosticRow
                  id="agents-window"
                  label={t("cursorProxy.diagAgentsWindow")}
                  value={agentsValue()}
                  tone={agentsTone()}
                  detail={d().agentsWindowState === "disabled" || d().agentsWindowState === "outdated"
                    ? t("cursorProxy.diagAgentsHookPending")
                    : null}
                />
              </View>
            );
          }}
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
  initializeCa: () => void;
  diagnoseTakeover?: () => Promise<TakeoverDiagnostic>;
  updater: UpdaterController;
  advanced?: AdvancedGateway;
  refreshTick?: number;
  onAdvancedMutated?: () => void;
}) {
  return (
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
                initializeCa={props.initializeCa} diagnoseTakeover={props.diagnoseTakeover} onCaAlertShown={props.onCaAlertShown} />
            )}
          </If>
          <If when={props.advanced}>
            {advanced => (
              <AdvancedSettings
                advanced={advanced()}
                models={props.snapshot()?.models ?? []}
                blocked={props.blocked}
                section="proxy"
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
                models={props.snapshot()?.models ?? []}
                blocked={props.blocked}
                section="models"
                refreshTick={props.refreshTick}
                onMutated={props.onAdvancedMutated}
              />
            )}
          </If>
        </If>
        <If when={props.tab === "tools"}>
          <If when={props.advanced}>
            {advanced => (
              <AdvancedSettings
                advanced={advanced()}
                models={props.snapshot()?.models ?? []}
                blocked={props.blocked}
                section="tools"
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
                models={props.snapshot()?.models ?? []}
                blocked={props.blocked}
                section="data"
                refreshTick={props.refreshTick}
                onMutated={props.onAdvancedMutated}
              />
            )}
          </If>
        </If>
      </Scroll>
    </View>
  );
}
