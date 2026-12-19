import type { ChannelRow, Gateway, ModelRow, ModelTestReceipt, Snapshot } from "cursor-byok/native";
import { appInfo, computed, effect, platform, Scroll, setColorScheme, signal, Storage, Text, View, type ViewRef } from "nsh";
import { Button, Radio, RadioGroup } from "nsh/base";
import { setLocale, t } from "nsh/i18n";
import { isInstalledBuild } from "../shell/Build";
import { scrollbar } from "../ui/Scrollbar";
import { count } from "./CallFormat";
import { modelSetup } from "./ChannelAccess";
import { CommitSettings, type CommitActions } from "./CommitSettings";
import { Diagnostics, type DiagnosticsState } from "./Diagnostics";
import { ExternalApi, type ExternalApiActions } from "./ExternalApi";
import { GlobalPricing, type GlobalPricingActions } from "./GlobalPricing";
import { LaunchAtLogin } from "./LaunchAtLogin";
import { DetachedTest, modelConfirmation, ModelTest, type ModelTesting } from "./ModelTest";
import { preference } from "./Preferences";
import { Recording, type RecordingActions } from "./Recording";
import { Storage as StoragePreview, type StoragePreviewState } from "./Storage";
import { UpgradeBackups } from "./UpgradeBackups";

const system = { value: "system", label: () => t("settings.system") } as const;
const languages = [
  system,
  { value: "zh-CN", label: () => "简体中文" },
  { value: "en-US", label: () => "English" },
  { value: "pt-BR", label: () => "Português (Brasil)" },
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

const language = preference("language", languages, value => setLocale(value === "system" ? null : value), Storage);
export const theme = preference("theme", themes, setColorScheme, Storage);
const startup = preference("startup", startupChoices, undefined, Storage);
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
  return (
    <View class="flex-row flex-wrap items-center justify-between gap-5 px-[18px] py-3.5">
      <Text class="text-[13px] font-semibold text-foreground">{props.title}</Text>
      <RadioGroup axis="horizontal" accessibilityLabel={props.title} class="flex-row gap-0.5 rounded-[9px] border border-border bg-capsule p-0.5">
        <Each of={option.choices}>
          {item => (
            <Radio
              testID={`settings-${option.name}-${item().value}`}
              checked={option.current() === item().value}
              accessibilityLabel={item().label()}
              onChange={({ checked }) => { if (checked) void option.update(item().value); }}
              class={`h-6 items-center justify-center rounded-[7px] px-[9px] focus-visible:ring-2 focus-visible:ring-primary ${
                option.current() === item().value ? "bg-selected shadow-sm" : "hover:bg-muted"
              }`}
            >
              <Text class={option.current() === item().value ? "text-xs font-semibold text-foreground" : "text-xs font-medium text-muted-foreground"}>
                {item().label()}
              </Text>
            </Radio>
          )}
        </Each>
      </RadioGroup>
      <If when={option.failure()}>
        {operation => (
          <View class="w-full flex-row items-center gap-3">
            <Text testID={`settings-${option.name}-error`} role="alert" class="min-w-0 flex-1 text-xs text-destructive">
              {operation() === "read" ? t("settings.preferenceReadFailed")
                : option.name === "startup" ? t("settings.startupWriteFailed") : t("settings.preferenceWriteFailed")}
            </Text>
            <Button testID={`settings-${option.name}-retry`} disabled={option.busy()} busy={option.busy()}
              accessibilityLabel={t("nav.retry")} accessibilityHint={props.title} onPress={() => void option.retry()}
              class="h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-foreground">{t("nav.retry")}</Text>
            </Button>
          </View>
        )}
      </If>
    </View>
  );
}

function ModelPreflight(props: {
  model: ModelRow;
  channel?: ChannelRow;
  blocked: boolean;
  onEditChannel: (channel: ChannelRow) => void;
}) {
  const enabled = () => props.channel?.hasEnabledGrant;
  return (
    <View class="flex-row flex-wrap items-center gap-x-4 gap-y-1 border-t border-border pt-2">
      <Text testID="preflight-protocol" role="text" class="text-xs text-muted-foreground">
        {t(props.model.supportsAgent ? "preflight.supported" : "preflight.unsupported")}
      </Text>
      <Text testID="preflight-grant" role="text" accessibilityLiveRegion="polite"
        class={enabled() === false ? "text-xs font-medium text-destructive" : "text-xs text-muted-foreground"}>
        {t(enabled() === undefined ? "preflight.unknown" : enabled() ? "preflight.enabled" : "preflight.blocked")}
      </Text>
      <If when={enabled() === false ? props.channel : undefined}>
        {channel => (
          <Button testID="preflight-edit-channel" hasPopup accessibilityLabel={t("channels.editNamed", { name: channel().name })}
            disabled={props.blocked} onPress={() => props.onEditChannel(channel())}
            class="h-7 shrink-0 justify-center rounded-lg px-2 hover:bg-accent disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
            <Text class="text-xs font-medium text-primary">{t("channels.edit")}</Text>
          </Button>
        )}
      </If>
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
          class={`h-7 justify-center rounded-lg px-2 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
            selected() ? "bg-accent" : "hover:bg-muted"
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

function CursorIntegration(props: {
  data: Snapshot;
  caRequired: number;
  blocked: boolean;
  initializeCa: () => void;
}) {
  let card: ViewRef | undefined;
  const caState = () => props.data.cursorProxy.caState;
  const needsInit = () => caState() === "missing" || caState() === "invalid";
  const installCommand = () => caState() !== "ready" && props.data.cursorProxy.caInstallCommand
    ? props.data.cursorProxy.caInstallCommand : undefined;
  effect(() => {
    if (props.caRequired > 0 && caState() !== "ready") card?.reveal({ vertical: "nearest", animated: false });
  });
  return (
    <View ref={view => { card = view; }} testID="cursor-proxy-card" class="overflow-hidden rounded-[14px] border border-border bg-card">
      <View class="h-11 flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px]">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("cursorProxy.title")}</Text>
        <Text testID="cursor-ca-state" role="text" accessibilityLiveRegion="polite"
          class={caState() === "ready" ? "text-xs font-medium text-primary"
            : caState() === "untrusted" || caState() === "invalid" ? "text-xs font-medium text-destructive" : "text-xs text-muted-foreground"}>
          {caStateLabel(caState())}
        </Text>
      </View>
      <View class="gap-2.5 px-[18px] py-3.5">
        <View class="flex-row items-center justify-between gap-3">
          <Text testID="cursor-proxy-hint" role="text" class="min-w-0 flex-1 text-[13px] text-muted-foreground">{proxyHint(props.data)}</Text>
          <If when={needsInit()}>
            <Button testID="cursor-ca-init" disabled={props.blocked} onPress={props.initializeCa}
              accessibilityLabel={t("cursorProxy.initializeCa")}
              class="h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-foreground">{t("cursorProxy.initializeCa")}</Text>
            </Button>
          </If>
        </View>
        <If when={props.caRequired > 0 && caState() !== "ready"}>
          <Text testID="cursor-ca-required" role="alert" class="text-xs text-destructive">{t("cursorProxy.requireTrust")}</Text>
        </If>
        <If when={installCommand()}>
          {command => <CaCommand command={command()} disabled={props.blocked} />}
        </If>
        <If when={props.data.cursorProxy.proxyUrl ? props.data.cursorProxy : undefined}>
          {proxy => (
            <View class="flex-row flex-wrap items-center justify-between gap-2 border-t border-border pt-2">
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
          )}
        </If>
      </View>
    </View>
  );
}

export function Settings(props: {
  snapshot: () => Snapshot | undefined;
  testing: ModelTesting;
  diagnostics: DiagnosticsState;
  storage: StoragePreviewState;
  recording: RecordingActions;
  externalApi: ExternalApiActions;
  globalPricing: GlobalPricingActions;
  upgradeBackups: Gateway["upgradeBackups"];
  commits: CommitActions;
  caRequired: number;
  initializeCa: () => void;
  writing: boolean;
  onModels: () => void;
  onEditChannel: (channel: ChannelRow) => void;
  onTestHistory: (id: string) => void;
  onTestDetails: (receipt: ModelTestReceipt) => void;
}) {
  const defaults = computed(() => props.snapshot()?.models.filter(model => model.isDefault));
  const setup = computed(() => {
    const data = props.snapshot();
    if (!data) return;
    const current = modelSetup(data);
    switch (current.step) {
      case "add": return { hint: t("models.empty"), action: t("channels.create") };
      case "enable": return { hint: t("channels.noEnabledModels"), action: t("setup.enableAction") };
      case "key": return { hint: t("setup.keyHint"), action: current.channel ? t("channels.edit") : t("setup.enableAction") };
      case "test": return { hint: t("settings.chooseDefault"), action: t("nav.models") };
    }
  });
  const confirming = signal<ModelRow | null>(null);
  const preview = modelConfirmation(confirming, defaults);
  return (
    <Scroll testID="settings-scroll" scrollbar={scrollbar(t("nav.settings"))} class="-mr-3 min-h-0 flex-1" contentClass="gap-4 pb-4 pr-3">
      <View class="rounded-[14px] border border-border bg-card">
        <PreferenceRow title={t("settings.language")} preference={language} />
        <View class="h-px bg-border" />
        <PreferenceRow title={t("settings.theme")} preference={theme} />
      </View>
      <If when={props.snapshot()}>
        <View class="overflow-hidden rounded-[14px] border border-border bg-card">
          <View class="min-h-11 flex-row flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b border-border bg-muted/50 px-[18px] py-2">
            <Text role="header" class="text-sm font-semibold text-foreground">{t("models.defaultModel")}</Text>
            <Text testID="preflight-scope" role="text" class="text-xs text-muted-foreground">{t("preflight.scope")}</Text>
          </View>
          <View class="gap-2 px-[18px] py-3.5">
            <DetachedTest scope="settings" models={defaults() ?? []} testing={props.testing} />
            <If when={defaults()?.length === 0}>
              <View class="flex-row items-center justify-between gap-3">
                <Text testID="preflight-unset" role="text" class="min-w-0 flex-1 text-[13px] text-muted-foreground">{setup()?.hint}</Text>
                <Button
                  testID="settings-models"
                  accessibilityLabel={setup()?.action}
                  disabled={props.testing.blocked()}
                  onPress={props.onModels}
                  class="h-8 justify-center rounded-lg px-3 hover:bg-accent disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                >
                  <Text class="text-[13px] font-medium text-primary">{setup()?.action}</Text>
                </Button>
              </View>
            </If>
            <Each of={defaults()} key={model => model.id}>
              {model => {
                const channel = computed(() => props.snapshot()?.channels.find(row => row.id === model().channelId));
                return <>
                  <ModelTest scope="settings" model={model()} channel={channel()}
                    testing={props.testing} confirming={preview()?.id === model().id} onHistory={props.onTestHistory} onDetails={props.onTestDetails}
                    setConfirming={open => confirming.set(open ? model() : null)} />
                  <ModelPreflight model={model()} channel={channel()} blocked={props.testing.blocked()} onEditChannel={props.onEditChannel} />
                </>;
              }}
            </Each>
          </View>
        </View>
      </If>
      <If when={props.snapshot()}>
        {data => (
          <CursorIntegration data={data()} caRequired={props.caRequired} blocked={props.testing.blocked()}
            initializeCa={props.initializeCa} />
        )}
      </If>
      <Diagnostics state={props.diagnostics} />
      <View class="overflow-hidden rounded-[14px] border border-border bg-card">
        <View class="h-11 justify-center border-b border-border bg-muted/50 px-[18px]">
          <Text role="header" class="text-sm font-semibold text-foreground">{t("settings.storage")}</Text>
        </View>
        <View class="flex-row flex-wrap items-center justify-between gap-3 px-[18px] py-3.5">
          <Text class="min-w-0 flex-1 text-[13px] text-muted-foreground">
            {isInstalledBuild(appInfo()) ? t("settings.installed") : t("settings.independent")}
          </Text>
          <If when={props.snapshot()}>
            {data => (
              <Text role="text" testID="settings-records" class="text-[13px] tabular-nums text-foreground">
                {t("settings.records", { calls: count(data().callCount), traces: count(data().traceCount) })}
              </Text>
            )}
          </If>
        </View>
        <StoragePreview state={props.storage} />
        <UpgradeBackups query={props.upgradeBackups} />
      </View>
      <If when={props.snapshot()}>
        <Recording actions={props.recording} blocked={props.testing.blocked()} />
      </If>
      <If when={props.snapshot()}>
        {data => <CommitSettings snapshot={data()} actions={props.commits} writing={props.writing} blocked={props.testing.blocked()} />}
      </If>
      <If when={props.snapshot()}>
        <GlobalPricing actions={props.globalPricing} blocked={props.testing.blocked()} />
      </If>
      <LaunchAtLogin />
      <View class="rounded-[14px] border border-border bg-card">
        <PreferenceRow title={t("settings.startup")} preference={startup} />
        <Text testID="settings-startup-hint" role="text" class="px-[18px] pb-3.5 text-xs text-muted-foreground">
          {t("settings.startupHint")}
        </Text>
      </View>
      <If when={props.snapshot()}>
        {data => <ExternalApi current={data().externalApi} actions={props.externalApi} />}
      </If>
      <View class="flex-row items-center justify-between gap-3 px-1">
        <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{t("settings.privacy")}</Text>
        <Text class="shrink-0 text-xs tabular-nums text-muted-foreground">{t("settings.version")} · {appInfo().version ?? "—"}</Text>
      </View>
    </Scroll>
  );
}
