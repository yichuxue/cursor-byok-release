import type {
  AgentsWindowPatchState,
  AppAppearance,
  BackupExportRequest,
  BackupImportMode,
  BackupImportScope,
  BackupInspectResult,
  FetchProviderKind,
  GrokCliSettings,
  GrokSearchProtocol,
  ImageGenMode,
  ImageGenProtocol,
  ImageGenState,
  SearchProviderKind,
  SearchProviderPatch,
  SearchProviderView,
  SubagentMode,
  WebToolMode,
  WebToolsPatch,
  WebToolsState,
} from "cursor-byok/native";
import { appInfo, cleanup, computed, effect, Image, platform, signal, Storage, Text, token, View, type ViewRef } from "nsh";
import { Button, Dialog, Input, Radio, RadioGroup, Select, Switch } from "nsh/base";
import { t } from "nsh/i18n";
import downIcon from "../../assets/mdi/chevron-down.svg";
import closeIcon from "../../assets/mdi/close.svg";
import type { AdvancedGateway, AdvancedSnapshot, ModelRow } from "../shell/GatewayTypes";
import { DEFAULT_TOAST_TIMEOUT, ToastViewport, useToast } from "../ui/Toast";
import { count } from "./CallFormat";
import { language, startup, theme } from "./Settings";

const OFF_SENTINEL = "__off__";
const SESSION_MODEL_SENTINEL = "__session__";

const cardClass = "overflow-hidden rounded-[14px] border border-border bg-card";
const headerClass = "h-11 flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px]";
const subtleButtonClass = "h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const compactSubtleButtonClass = "h-7 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const primaryButtonClass = "h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-action px-3 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const compactPrimaryButtonClass = "h-7 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-action px-2.5 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const compactDangerButtonClass = "h-7 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-destructive/40 bg-destructive/10 px-2.5 transition-colors duration-150 hover:bg-destructive/20 active:opacity-80 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const inputClass = "h-8 min-w-0 rounded-lg border border-input bg-background px-2.5 text-xs text-foreground placeholder:text-muted-foreground focus:border-primary disabled:opacity-50";
const radioGroupClass = "flex-row gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5";
const selectPopupClass = "max-h-64 rounded-lg border border-border bg-card p-1 shadow-md";
const selectItemClass = "h-7 justify-center rounded-md px-2 text-xs text-foreground focus:bg-muted selected:bg-accent selected:focus:bg-accent selected:text-primary";
const switchClass = "rounded-full disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const switchTrackClass = "h-5 w-9 rounded-full bg-muted-foreground p-0.5 checked:bg-action";
const switchThumbClass = "size-4 rounded-full bg-white checked:translate-x-4";

const searchProviderOrder: readonly SearchProviderKind[] = [
  "duckduckgo",
  "byok-model",
  "exa",
  "tavily",
  "brave",
  "grok",
  "andi",
  "jina",
  "firecrawl",
];

const fetchProviders: readonly FetchProviderKind[] = ["builtin", "andi", "jina", "firecrawl"];

const defaultGrokCliSettings: GrokCliSettings = {
  promptSuggestions: true,
  promptSuggestionsModel: null,
  promptSuggestionsReasoningEffort: null,
  turnSummary: true,
  titleRefresh: true,
  sessionRecap: true,
  sessionSummaryModel: null,
  sessionSummaryReasoningEffort: null,
};

function radioClass(active: boolean) {
  return `group h-6 items-center justify-center rounded-[7px] border px-[9px] transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-50 ${
    active
      ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
      : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.07] active:bg-foreground/[0.12]"
  }`;
}

function radioTextClass(active: boolean) {
  return `text-xs font-medium transition-colors duration-150 ${
    active ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
  }`;
}

function searchProviderLabel(kind: SearchProviderKind): string {
  switch (kind) {
    case "byok-model": return t("advanced.providerByokModel");
    case "duckduckgo": return t("advanced.providerDuckduckgo");
    case "exa": return t("advanced.providerExa");
    case "tavily": return t("advanced.providerTavily");
    case "brave": return t("advanced.providerBrave");
    case "grok": return t("advanced.providerGrok");
    case "andi": return t("advanced.providerAndi");
    case "jina": return t("advanced.providerJina");
    case "firecrawl": return t("advanced.providerFirecrawl");
  }
}

function fetchProviderLabel(kind: FetchProviderKind): string {
  switch (kind) {
    case "builtin": return t("advanced.fetchBuiltin");
    case "andi": return t("advanced.providerAndi");
    case "jina": return t("advanced.providerJina");
    case "firecrawl": return t("advanced.providerFirecrawl");
  }
}

function providerSupportsKey(kind: SearchProviderKind) {
  return kind !== "duckduckgo" && kind !== "byok-model";
}

function providerSupportsBaseUrl(kind: SearchProviderKind) {
  return kind === "grok" || kind === "andi" || kind === "firecrawl" || kind === "exa" || kind === "tavily" || kind === "brave" || kind === "jina";
}

function agentsWindowStatusLabel(state: AgentsWindowPatchState): string {
  switch (state) {
    case "enabled": return t("advanced.agentsWindowEnabled");
    case "disabled": return t("advanced.agentsWindowDisabled");
    case "outdated": return t("advanced.agentsWindowOutdated");
    case "overwritten": return t("advanced.agentsWindowOverwritten");
    case "unreadable": return t("advanced.agentsWindowUnreadable");
    default: return t("advanced.agentsWindowNotFound");
  }
}

function isCaTrustRequiredError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error ?? "");
  return message.toLowerCase().includes("trust the local ca");
}

function agentsWindowErrorMessage(error: unknown): string {
  return isCaTrustRequiredError(error)
    ? t("cursorProxy.diagAgentsCaRequired")
    : t("advanced.actionFailed");
}

function agentsWindowStatusClass(state: AgentsWindowPatchState): string {
  switch (state) {
    case "enabled": return "text-xs font-medium text-primary";
    case "overwritten": return "text-xs font-medium text-chart-output";
    case "outdated":
    case "unreadable": return "text-xs font-medium text-destructive";
    default: return "text-xs text-muted-foreground";
  }
}

function formatModelTitle(model: ModelRow) {
  return model.name === model.model ? model.name : `${model.name} (${model.model})`;
}

function suggestedBackupFileName() {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  return `cursor-byok-backup-${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}.json`;
}

async function readStorageValue(key: string): Promise<string | null> {
  try {
    return await Storage.getItem(key);
  } catch {
    return null;
  }
}

function toSearchPatches(
  providers: SearchProviderView[],
  override?: {
    kind: SearchProviderKind;
    enabled?: boolean;
    apiKey?: string | null;
    baseUrl?: string | null;
    modelId?: string | null;
    grokProtocol?: GrokSearchProtocol | null;
    grokXSearch?: boolean;
  },
): SearchProviderPatch[] {
  return providers.map(item => {
    const patch = override && override.kind === item.kind ? override : undefined;
    return {
      kind: item.kind,
      enabled: patch?.enabled ?? item.enabled,
      apiKey: patch?.apiKey !== undefined ? patch.apiKey : null,
      baseUrl: patch?.baseUrl !== undefined ? patch.baseUrl : item.baseUrl ?? null,
      modelId: patch?.modelId !== undefined ? patch.modelId : item.modelId ?? null,
      reasoningEffort: item.reasoningEffort ?? null,
      grokProtocol: patch?.grokProtocol !== undefined ? patch.grokProtocol : item.grokProtocol ?? null,
      grokXSearch: patch?.grokXSearch !== undefined ? patch.grokXSearch : item.grokXSearch,
    };
  });
}

function baseWebToolsPatch(wt: WebToolsState): WebToolsPatch {
  return {
    searchMode: wt.searchMode,
    searchProviders: toSearchPatches(wt.searchProviders),
    searchParallel: wt.searchParallel,
    searchMaxResults: wt.searchMaxResults,
    fetchMode: wt.fetchMode,
    fetchProvider: wt.fetchProvider,
    fetchAndiApiKey: null,
    fetchAndiBaseUrl: wt.fetchAndiBaseUrl ?? null,
    fetchJinaApiKey: null,
    fetchFirecrawlApiKey: null,
    fetchFirecrawlBaseUrl: wt.fetchFirecrawlBaseUrl ?? null,
  };
}

function SelectableCommand(props: { testID: string; command: string; disabled: boolean }) {
  const selected = signal(false);
  let area: ViewRef;
  return (
    <View class="gap-1.5 rounded-lg border border-border bg-muted/50 px-3 py-2">
      <View selectable ref={view => { area = view; }} onSelectionChange={({ text }) => selected.set(text === props.command)}>
        <Text testID={props.testID} accessibilityLabel={props.command} class="font-mono text-xs text-foreground">
          {props.command}
        </Text>
      </View>
      <View class="flex-row flex-wrap items-center gap-2">
        <Button
          testID={`${props.testID}-select`}
          accessibilityLabel={t("advanced.selectCommand")}
          selected={selected()}
          disabled={props.disabled}
          onPress={() => { if (!props.disabled) area.selectAll(); }}
          class={`h-7 cursor-pointer justify-center rounded-lg px-2 transition-colors duration-150 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
            selected() ? "bg-accent" : "hover:bg-foreground/[0.10] active:bg-foreground/[0.16]"
          }`}
        >
          <Text class="text-xs font-medium text-primary">{t("advanced.selectCommand")}</Text>
        </Button>
        <If when={selected()}>
          <Text role="text" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">
            {t("advanced.commandShortcut", { shortcut: platform.os === "macos" ? "⌘C" : "Ctrl+C" })}
          </Text>
        </If>
      </View>
    </View>
  );
}

function SegmentedControl<T extends string>(props: {
  testID: string;
  accessibilityLabel: string;
  value: T;
  options: readonly { value: T; label: () => string }[];
  disabled: boolean;
  onChange: (value: T) => void;
}) {
  return (
    <RadioGroup axis="horizontal" accessibilityLabel={props.accessibilityLabel} style={{ userSelect: "none" }} class={radioGroupClass}>
      <Each of={props.options}>
        {option => {
          const active = () => props.value === option().value;
          return (
            <Radio
              testID={`${props.testID}-${option().value}`}
              checked={active()}
              disabled={props.disabled}
              accessibilityLabel={option().label()}
              onChange={({ checked }) => { if (checked && !active() && !props.disabled) props.onChange(option().value); }}
              class={radioClass(active())}
            >
              <Text class={radioTextClass(active())}>{option().label()}</Text>
            </Radio>
          );
        }}
      </Each>
    </RadioGroup>
  );
}

function ModelPickerSelect(props: {
  testID: string;
  accessibilityLabel: string;
  value: string | null | undefined;
  models: ModelRow[];
  emptyLabel: string;
  emptySentinel: string;
  disabled: boolean;
  onChange: (modelId: string | null) => void;
}) {
  const items = computed(() => {
    const list = [
      { value: props.emptySentinel, title: props.emptyLabel },
      ...props.models.map(row => ({ value: row.id, title: formatModelTitle(row) })),
    ];
    const current = props.value;
    if (current && !list.some(item => item.value === current)) {
      list.push({ value: current, title: current });
    }
    return list;
  });
  const selectedValue = () => props.value || props.emptySentinel;
  const label = () => items().find(item => item.value === selectedValue())?.title ?? props.emptyLabel;

  return (
    <Select
      accessibilityLabel={props.accessibilityLabel}
      disabled={props.disabled}
      items={items()}
      value={selectedValue()}
      onChange={({ value }) => {
        if (value == null) return;
        const next = value === props.emptySentinel ? null : value;
        if (next !== (props.value ?? null)) props.onChange(next);
      }}
      cover={false}
      offset={4}
      popupClass={selectPopupClass}
      itemClass={selectItemClass}
      trigger={
        <View testID={props.testID} class="h-8 w-[220px] shrink-0 cursor-pointer flex-row items-center gap-2 rounded-lg border border-border bg-background px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{label()}</Text>
          <Image src={downIcon} class="size-3.5 shrink-0" style={{ tintColor: token("muted-foreground") }} />
        </View>
      }
    />
  );
}

function ClearAllCallsDialog(props: {
  busy: boolean;
  confirm: () => void;
  close: () => void;
}) {
  return (
    <Dialog
      testID="advanced-clear-all-dialog"
      accessibilityLabel={t("advanced.clearAllTitle")}
      animation="fade"
      backdropTestID="advanced-clear-all-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!props.busy}
      closeOnEscape={!props.busy}
      closeOnSwipe={false}
      onOpenChange={() => { if (!props.busy) props.close(); }}
      class="m-auto w-[90%] max-w-[420px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.clearAllTitle")}</Text>
        <Button
          testID="advanced-clear-all-close"
          accessibilityLabel={t("channels.close")}
          disabled={props.busy}
          onPress={props.close}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <View selectable class="px-[18px] py-4">
        <Text class="text-[13px] leading-relaxed text-muted-foreground">{t("advanced.clearAllConfirm")}</Text>
      </View>
      <View style={{ userSelect: "none" }} class="flex-row items-center justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button testID="advanced-clear-all-cancel" disabled={props.busy} onPress={props.close} class={subtleButtonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button
          testID="advanced-clear-all-confirm"
          disabled={props.busy}
          onPress={props.confirm}
          class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-destructive px-3 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-destructive"
        >
          <Text class="text-[13px] font-medium text-white">{t("advanced.clearAllCalls")}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}

function ExportBackupDialog(props: {
  advanced: AdvancedGateway;
  snapshot: AdvancedSnapshot;
  close: () => void;
}) {
  const toast = useToast();
  const includeSecrets = signal(false);
  const password = signal("");
  const running = signal(false);
  let active = true;
  cleanup(() => {
    active = false;
    password.set("");
  });

  async function runExport() {
    if (running()) return;
    running.set(true);
    try {
      const path = await props.advanced.pickBackupExportPath(suggestedBackupFileName());
      if (!active || !path) return;
      const [themePref, langPref, startupPref] = await Promise.all([
        readStorageValue("settings.theme"),
        readStorageValue("settings.language"),
        readStorageValue("settings.startup"),
      ]);
      const appearance: AppAppearance = themePref === "light" || themePref === "dark" ? themePref : "system";
      const locale = langPref === "zh-CN" || langPref === "en-US" ? langPref : null;
      const request: BackupExportRequest = {
        path,
        includeSecrets: includeSecrets(),
        password: password() ? password() : null,
        appVersion: appInfo().version ?? "3.0.0",
        clientState: {
          preferredProxyPort: props.snapshot.harness.preferredProxyPort ?? null,
          grokCli: props.snapshot.harness.grokCli.settings ?? defaultGrokCliSettings,
          desktop: {
            showDockIcon: true,
            silentStart: startupPref === "background",
            interfaceFont: "system",
          },
          ui: {
            appearance,
            locale,
            autoUpdateCheck: true,
          },
        },
      };
      const result = await props.advanced.exportBackup(request);
      if (!active) return;
      toast.show({
        id: "advanced-backup",
        testID: "advanced-backup-toast",
        tone: "success",
        message: () => t("advanced.backupExportSuccess", {
          file: result.fileName,
          providers: String(result.customProviderCount),
          models: String(result.modelCount),
        }),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      props.close();
    } catch {
      if (!active) return;
      toast.show({
        id: "advanced-backup",
        testID: "advanced-backup-toast",
        tone: "error",
        message: () => t("advanced.backupExportFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } finally {
      if (active) running.set(false);
    }
  }

  return (
    <Dialog
      testID="advanced-backup-export-dialog"
      accessibilityLabel={t("advanced.backupExportTitle")}
      animation="fade"
      backdropTestID="advanced-backup-export-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!running()}
      closeOnEscape={!running()}
      closeOnSwipe={false}
      onOpenChange={() => { if (!running()) props.close(); }}
      class="m-auto w-[90%] max-w-[460px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.backupExportTitle")}</Text>
        <Button
          testID="advanced-backup-export-close"
          accessibilityLabel={t("channels.close")}
          disabled={running()}
          onPress={props.close}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <View selectable class="gap-3.5 px-[18px] py-4">
        <View class="flex-row items-center justify-between gap-4">
          <View class="min-w-0 flex-1 gap-0.5">
            <Text class="text-[13px] font-semibold text-foreground">{t("advanced.backupIncludeSecrets")}</Text>
            <Text class="text-xs text-muted-foreground">{t("advanced.backupIncludeSecretsHint")}</Text>
          </View>
          <Switch
            testID="advanced-backup-include-secrets"
            checked={includeSecrets()}
            disabled={running()}
            accessibilityLabel={t("advanced.backupIncludeSecrets")}
            onChange={({ checked }) => includeSecrets.set(checked)}
            hitSlop={5}
            class={switchClass}
            trackClass={switchTrackClass}
            thumbClass={switchThumbClass}
          />
        </View>
        <View class="gap-1">
          <Text class="text-xs font-medium text-foreground">{t("advanced.backupPassword")}</Text>
          <Input
            testID="advanced-backup-export-password"
            value={password()}
            disabled={running()}
            masked
            autoComplete="off"
            autoCorrect={false}
            autoCapitalize="none"
            placeholder={t("advanced.backupPasswordPlaceholder")}
            accessibilityLabel={t("advanced.backupPassword")}
            onChange={({ value }) => password.set(value)}
            class={inputClass}
          />
          <Text class="text-xs text-muted-foreground">{t("advanced.backupPasswordHint")}</Text>
        </View>
      </View>
      <View style={{ userSelect: "none" }} class="flex-row items-center justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button testID="advanced-backup-export-cancel" disabled={running()} onPress={props.close} class={subtleButtonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="advanced-backup-export-confirm" disabled={running()} onPress={() => void runExport()} class={primaryButtonClass}>
          <Text class="text-[13px] font-medium text-primary-foreground">
            {running() ? t("advanced.saving") : t("advanced.backupExportAction")}
          </Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}

function ImportBackupDialog(props: {
  advanced: AdvancedGateway;
  path: string;
  initial: BackupInspectResult;
  onImported: () => Promise<void>;
  close: () => void;
}) {
  const toast = useToast();
  const inspected = signal<BackupInspectResult>(props.initial);
  const password = signal("");
  const scope = signal<BackupImportScope>("all");
  const mode = signal<BackupImportMode>("merge");
  const running = signal(false);
  let active = true;
  cleanup(() => {
    active = false;
    password.set("");
  });

  const needsPassword = () => inspected().status === "needs-password" || inspected().status === "wrong-password";

  async function unlock() {
    if (running() || !password()) return;
    running.set(true);
    try {
      const next = await props.advanced.inspectBackup(props.path, password());
      if (!active) return;
      inspected.set(next);
      if (next.status === "wrong-password") {
        toast.show({
          id: "advanced-backup",
          testID: "advanced-backup-toast",
          tone: "error",
          message: () => t("advanced.backupWrongPassword"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
      }
    } catch {
      if (!active) return;
      toast.show({
        id: "advanced-backup",
        testID: "advanced-backup-toast",
        tone: "error",
        message: () => t("advanced.backupInspectFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } finally {
      if (active) running.set(false);
    }
  }

  async function confirmImport() {
    const current = inspected();
    if (running() || current.status !== "ready") return;
    running.set(true);
    try {
      const result = await props.advanced.importBackup({
        path: props.path,
        expectedDigest: current.contentDigest,
        scope: scope(),
        mode: mode(),
        password: password() ? password() : null,
      });
      if (!active) return;
      if (scope() === "all") {
        const imported = result.importedClientState;
        if (imported.harness) {
          await props.advanced.setPreferredPort(imported.harness.preferredProxyPort ?? null).catch(() => {});
        }
        if (imported.grokCli) {
          await props.advanced.setGrokCliSettings(imported.grokCli).catch(() => {});
        }
        if (imported.ui) {
          const { appearance, locale } = imported.ui;
          if (appearance === "system" || appearance === "light" || appearance === "dark") {
            await theme.update(appearance).catch(() => {});
          }
          const nextLocale = locale == null ? "system" : locale;
          if (nextLocale === "system" || nextLocale === "zh-CN" || nextLocale === "en-US") {
            await language.update(nextLocale).catch(() => {});
          }
        }
        if (imported.desktop && typeof imported.desktop.silentStart === "boolean") {
          await startup.update(imported.desktop.silentStart ? "background" : "window").catch(() => {});
        }
      }
      await props.onImported();
      if (!active) return;
      toast.show({
        id: "advanced-backup",
        testID: "advanced-backup-toast",
        tone: "success",
        message: () => t("advanced.backupImportSuccess", {
          providers: String(result.customProviderCount),
          models: String(result.modelCount),
        }),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      props.close();
    } catch {
      if (!active) return;
      toast.show({
        id: "advanced-backup",
        testID: "advanced-backup-toast",
        tone: "error",
        message: () => t("advanced.backupImportFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } finally {
      if (active) running.set(false);
    }
  }

  return (
    <Dialog
      testID="advanced-backup-import-dialog"
      accessibilityLabel={t("advanced.backupImportTitle")}
      animation="fade"
      backdropTestID="advanced-backup-import-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!running()}
      closeOnEscape={!running()}
      closeOnSwipe={false}
      onOpenChange={() => { if (!running()) props.close(); }}
      class="m-auto w-[90%] max-w-[480px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.backupImportTitle")}</Text>
        <Button
          testID="advanced-backup-import-close"
          accessibilityLabel={t("channels.close")}
          disabled={running()}
          onPress={props.close}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <View selectable class="gap-3.5 px-[18px] py-4">
        <View class="flex-row flex-wrap items-center gap-2">
          <Text class="min-w-0 shrink truncate font-mono text-xs font-semibold text-foreground">{inspected().fileName}</Text>
          <If when={inspected().encrypted}>
            <View class="rounded border border-primary/25 bg-primary/10 px-1.5 py-0.5">
              <Text class="text-[10px] font-medium text-primary">{t("advanced.backupEncryptedBadge")}</Text>
            </View>
          </If>
          <View class="rounded border border-border bg-muted px-1.5 py-0.5">
            <Text class="text-[10px] font-medium text-muted-foreground">
              {t(inspected().includesSecrets ? "advanced.backupSecretsBadge" : "advanced.backupNoSecretsBadge")}
            </Text>
          </View>
        </View>
        <If when={needsPassword()} else={
          <View class="gap-3">
            <If when={inspected().preview}>
              {preview => (
                <Text testID="advanced-backup-preview" class="rounded-lg border border-border bg-muted/50 px-3 py-2 text-xs text-foreground">
                  {t("advanced.backupPreviewSummary", {
                    providers: String(preview().customProviderCount),
                    models: String(preview().modelCount),
                    keys: String(preview().keyCount),
                  })}
                </Text>
              )}
            </If>
            <View class="flex-row flex-wrap items-center justify-between gap-3">
              <Text class="text-xs font-medium text-foreground">{t("advanced.backupScope")}</Text>
              <SegmentedControl<BackupImportScope>
                testID="advanced-backup-scope"
                accessibilityLabel={t("advanced.backupScope")}
                value={scope()}
                disabled={running()}
                options={[
                  { value: "all", label: () => t("advanced.backupScopeAll") },
                  { value: "providers-only", label: () => t("advanced.backupScopeProvidersOnly") },
                ]}
                onChange={scope.set}
              />
            </View>
            <View class="flex-row flex-wrap items-center justify-between gap-3">
              <Text class="text-xs font-medium text-foreground">{t("advanced.backupMode")}</Text>
              <SegmentedControl<BackupImportMode>
                testID="advanced-backup-mode"
                accessibilityLabel={t("advanced.backupMode")}
                value={mode()}
                disabled={running()}
                options={[
                  { value: "merge", label: () => t("advanced.backupModeMerge") },
                  { value: "replace", label: () => t("advanced.backupModeReplace") },
                ]}
                onChange={mode.set}
              />
            </View>
          </View>
        }>
          <View class="gap-1.5">
            <Text class="text-xs font-medium text-foreground">{t("advanced.backupImportPassword")}</Text>
            <View class="flex-row items-center gap-2">
              <Input
                testID="advanced-backup-import-password"
                value={password()}
                disabled={running()}
                masked
                autoComplete="off"
                autoCorrect={false}
                autoCapitalize="none"
                placeholder={t("advanced.backupImportPasswordPlaceholder")}
                accessibilityLabel={t("advanced.backupImportPassword")}
                onChange={({ value }) => password.set(value)}
                onSubmit={() => void unlock()}
                class={`${inputClass} flex-1`}
              />
              <Button testID="advanced-backup-decrypt" disabled={running() || !password()} onPress={() => void unlock()} class={primaryButtonClass}>
                <Text class="text-xs font-medium text-primary-foreground">{t("advanced.backupDecrypt")}</Text>
              </Button>
            </View>
          </View>
        </If>
      </View>
      <View style={{ userSelect: "none" }} class="flex-row items-center justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button testID="advanced-backup-import-cancel" disabled={running()} onPress={props.close} class={subtleButtonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <If when={!needsPassword()}>
          <Button testID="advanced-backup-import-confirm" disabled={running()} onPress={() => void confirmImport()} class={primaryButtonClass}>
            <Text class="text-[13px] font-medium text-primary-foreground">
              {running() ? t("advanced.saving") : t("advanced.backupImportConfirm")}
            </Text>
          </Button>
        </If>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}

export type AdvancedSection = "proxy" | "models" | "tools" | "data";

function sectionTitle(section: AdvancedSection): string {
  switch (section) {
    case "proxy": return t("advanced.proxyPortTitle");
    case "models": return t("advanced.modelOptionsTitle");
    case "tools": return t("advanced.toolsTitle");
    case "data": return t("advanced.callStorageTitle");
  }
}

export function AdvancedSettings(props: {
  advanced: AdvancedGateway;
  models: ModelRow[];
  blocked: boolean;
  section: AdvancedSection;
  caState: string | null;
  refreshTick?: number;
  onMutated?: () => void;
  agentsWindowRestartHint?: boolean;
  onAgentsWindowRestartHint?: (show: boolean) => void;
}) {
  const toast = useToast();
  const state = signal<AdvancedSnapshot | undefined>(undefined);
  const loading = signal(true);
  const busy = signal(false);

  // Proxy port draft
  const portText = signal("");
  const localAgentsWindowRestartHint = signal(false);
  const showAgentsWindowRestartHint = () =>
    props.agentsWindowRestartHint !== undefined
      ? props.agentsWindowRestartHint
      : localAgentsWindowRestartHint();
  const setAgentsWindowRestartHint = (show: boolean) => {
    localAgentsWindowRestartHint.set(show);
    props.onAgentsWindowRestartHint?.(show);
  };

  // WebSearch drafts
  const activeSearchKind = signal<SearchProviderKind | undefined>(undefined);
  const searchMaxResultsText = signal("10");
  const searchApiKeyDraft = signal("");
  const searchBaseUrlDraft = signal("");
  const searchModelDraft = signal("");
  const searchGrokProtocolDraft = signal<GrokSearchProtocol>("responses");
  const searchGrokXSearchDraft = signal(false);

  // WebFetch drafts
  const fetchApiKeyDraft = signal("");
  const fetchBaseUrlDraft = signal("");

  // ImageGen drafts
  const imageProtocolDraft = signal<ImageGenProtocol>("openai-images");
  const imageBaseUrlDraft = signal("");
  const imageModelDraft = signal("");
  const imageApiKeyDraft = signal("");

  // Dialogs
  const clearAllConfirmOpen = signal(false);
  const exportDialogOpen = signal(false);
  const importTarget = signal<{ path: string; initial: BackupInspectResult } | undefined>(undefined);

  let active = true;
  let loadSeq = 0;
  let pendingReload = false;
  let applyEpoch = 0;
  const applyGuidanceVerified = signal(false);

  const liveCaReady = () => props.caState === "ready";
  const isActionableApplyState = (s: AgentsWindowPatchState) =>
    s === "disabled" || s === "outdated" || s === "overwritten";

  function invalidateApplyGuidance(scheduleReload = false) {
    applyEpoch++;
    applyGuidanceVerified.set(false);
    if (scheduleReload) {
      if (busy()) pendingReload = true;
      else void reload();
    }
  }

  function syncSearchProviderDraft(wt: WebToolsState, kind: SearchProviderKind) {
    const found = wt.searchProviders.find(item => item.kind === kind);
    searchApiKeyDraft.set("");
    searchBaseUrlDraft.set(found?.baseUrl ?? "");
    searchModelDraft.set(found?.modelId ?? "");
    searchGrokProtocolDraft.set(found?.grokProtocol ?? "responses");
    searchGrokXSearchDraft.set(found?.grokXSearch ?? false);
  }

  function syncFetchProviderDraft(wt: WebToolsState, provider: FetchProviderKind) {
    fetchApiKeyDraft.set("");
    if (provider === "andi") fetchBaseUrlDraft.set(wt.fetchAndiBaseUrl ?? "");
    else if (provider === "firecrawl") fetchBaseUrlDraft.set(wt.fetchFirecrawlBaseUrl ?? "");
    else fetchBaseUrlDraft.set("");
  }

  function syncImageGenDraft(ig: ImageGenState) {
    imageProtocolDraft.set(ig.protocol);
    imageBaseUrlDraft.set(ig.baseUrl ?? "");
    imageModelDraft.set(ig.model ?? "");
    imageApiKeyDraft.set("");
  }

  function syncDrafts(snapshot: AdvancedSnapshot) {
    portText.set(snapshot.harness.preferredProxyPort == null ? "" : String(snapshot.harness.preferredProxyPort));
    searchMaxResultsText.set(String(snapshot.webTools.searchMaxResults));
    const currentKind = activeSearchKind();
    const chosenKind: SearchProviderKind = currentKind && snapshot.webTools.searchProviders.some(p => p.kind === currentKind)
      ? currentKind
      : snapshot.webTools.searchProviders.find(p => p.enabled)?.kind
        ?? snapshot.webTools.searchProviders[0]?.kind
        ?? "duckduckgo";
    activeSearchKind.set(chosenKind);
    syncSearchProviderDraft(snapshot.webTools, chosenKind);
    syncFetchProviderDraft(snapshot.webTools, snapshot.webTools.fetchProvider);
    syncImageGenDraft(snapshot.imageGen);
  }

  async function reload() {
    const seq = ++loadSeq;
    const epochAtStart = applyEpoch;
    const liveCaAtStart = props.caState;
    loading.set(true);
    try {
      const next = await props.advanced.snapshot();
      if (!active || seq !== loadSeq || busy()) return;
      if (props.caState !== liveCaAtStart && next.harness.ca !== props.caState) {
        applyGuidanceVerified.set(false);
        return;
      }
      const previousAgents = state()?.harness.agentsWindow;
      toast.clear("advanced-load");
      if (
        previousAgents?.pendingAction === "apply"
        && next.harness.agentsWindow.state === "enabled"
        && !next.harness.agentsWindow.pendingAction
      ) {
        setAgentsWindowRestartHint(true);
      } else if (next.harness.agentsWindow.state !== "enabled") {
        setAgentsWindowRestartHint(false);
      }
      const nextAw = next.harness.agentsWindow;
      applyGuidanceVerified.set(
        nextAw.pendingAction === "apply"
        && next.harness.ca === "ready"
        && liveCaReady()
        && epochAtStart === applyEpoch
        && isActionableApplyState(nextAw.state),
      );
      state.set(next);
      syncDrafts(next);
    } catch {
      if (!active || seq !== loadSeq || busy()) return;
      toast.show({
        id: "advanced-load",
        testID: "advanced-load-error",
        tone: "error",
        message: () => t("advanced.loadFailed"),
        timeout: state() ? DEFAULT_TOAST_TIMEOUT : null,
        action: {
          testID: "advanced-load-retry",
          label: () => t("nav.retry"),
          onPress: () => void reload(),
        },
      });
    } finally {
      if (active && seq === loadSeq) loading.set(false);
    }
  }

  void reload();

  let lastCaState = props.caState;
  effect(() => {
    const currentCa = props.caState;
    if (currentCa === lastCaState) return;
    const wasReady = lastCaState === "ready";
    lastCaState = currentCa;
    if (currentCa !== "ready") {
      invalidateApplyGuidance(false);
    } else if (!wasReady) {
      // CA recovered to ready: keep Apply guidance hidden until a fresh snapshot
      // re-verifies that pending Apply is still valid on disk.
      invalidateApplyGuidance(true);
    }
  });

  let lastRefreshTick = props.refreshTick;
  effect(() => {
    const tick = props.refreshTick;
    if (tick === lastRefreshTick) return;
    lastRefreshTick = tick;
    if (tick !== undefined) {
      if (busy()) pendingReload = true;
      else void reload();
    }
  });

  cleanup(() => {
    active = false;
    searchApiKeyDraft.set("");
    fetchApiKeyDraft.set("");
    imageApiKeyDraft.set("");
    toast.clear("advanced-load");
    toast.clear("advanced-status");
    toast.clear("advanced-backup");
  });

  const locked = () => props.blocked || busy() || loading();

  function showToast(tone: "success" | "error", message: () => string) {
    toast.show({
      id: "advanced-status",
      testID: "advanced-toast",
      tone,
      message,
      timeout: DEFAULT_TOAST_TIMEOUT,
    });
  }

  async function mutate(
    task: () => Promise<void>,
    options: {
      success?: () => string;
      error?: (error: unknown) => string;
      onError?: (error: unknown) => void;
      notifyParent?: boolean;
    } = {},
  ) {
    if (!active || locked()) return;
    // Invalidate any earlier in-flight snapshot so stale reads cannot overwrite
    // the fresh mutation state or clear a newly set restart notice.
    ++loadSeq;
    loading.set(false);
    busy.set(true);
    try {
      await task();
      if (!active) return;
      if (options.notifyParent !== false) props.onMutated?.();
      if (options.success) showToast("success", options.success);
    } catch (error) {
      if (!active) return;
      options.onError?.(error);
      showToast("error", () => (options.error ? options.error(error) : t("advanced.saveFailed")));
    } finally {
      if (active) {
        busy.set(false);
        if (pendingReload) {
          pendingReload = false;
          void reload();
        }
      }
    }
  }

  function applyAgentsHarnessResult(
    next: AdvancedSnapshot["harness"],
    epoch: number,
    allowRestartHint: boolean,
  ) {
    const nextAw = next.agentsWindow;
    const validApply = nextAw.pendingAction === "apply"
      && next.ca === "ready"
      && liveCaReady()
      && epoch === applyEpoch
      && isActionableApplyState(nextAw.state);
    applyGuidanceVerified.set(validApply);
    updateState({ harness: next });
    setAgentsWindowRestartHint(
      allowRestartHint && nextAw.state === "enabled" && !nextAw.pendingAction,
    );
  }

  function onAgentsWindowError(error: unknown, epoch: number) {
    if (!isCaTrustRequiredError(error) || epoch !== applyEpoch) return;
    applyEpoch++;
    applyGuidanceVerified.set(false);
    pendingReload = true;
    props.onMutated?.();
  }

  function updateState(patch: Partial<AdvancedSnapshot>) {
    state.update(prev => prev ? { ...prev, ...patch } : prev);
  }

  async function savePreferredPort() {
    const trimmed = portText().trim();
    let parsed: number | null;
    if (trimmed === "") {
      parsed = null;
    } else if (/^\d+$/.test(trimmed)) {
      const value = Number(trimmed);
      if (value === 0 || (value >= 1024 && value <= 65535)) parsed = value;
      else {
        showToast("error", () => t("advanced.preferredPortInvalid"));
        return;
      }
    } else {
      showToast("error", () => t("advanced.preferredPortInvalid"));
      return;
    }
    await mutate(async () => {
      const harness = await props.advanced.setPreferredPort(parsed);
      if (!active) return;
      updateState({ harness });
      portText.set(harness.preferredProxyPort == null ? "" : String(harness.preferredProxyPort));
    }, { success: () => t("advanced.saved") });
  }

  const activeSearchProvider = computed(() => {
    const wt = state()?.webTools;
    if (!wt) return undefined;
    return wt.searchProviders.find(item => item.kind === activeSearchKind()) ?? wt.searchProviders[0];
  });

  function selectSearchProvider(kind: SearchProviderKind) {
    activeSearchKind.set(kind);
    const wt = state()?.webTools;
    if (wt) syncSearchProviderDraft(wt, kind);
  }

  async function applyWebTools(
    patch: WebToolsPatch,
    options: { toastSaved?: boolean; syncSearch?: boolean; syncFetch?: boolean } = {},
  ) {
    await mutate(async () => {
      const webTools = await props.advanced.updateWebTools(patch);
      if (!active) return;
      updateState({ webTools });
      if (options.syncSearch) {
        searchMaxResultsText.set(String(webTools.searchMaxResults));
        const kind = activeSearchKind()
          ?? webTools.searchProviders.find(p => p.enabled)?.kind
          ?? webTools.searchProviders[0]?.kind
          ?? "duckduckgo";
        syncSearchProviderDraft(webTools, kind);
      }
      if (options.syncFetch) {
        syncFetchProviderDraft(webTools, webTools.fetchProvider);
      }
    }, options.toastSaved ? { success: () => t("advanced.saved") } : {});
  }

  async function saveSearchConfig() {
    const wt = state()?.webTools;
    const provider = activeSearchProvider();
    if (!wt || !provider) return;
    const maxRaw = searchMaxResultsText().trim();
    if (!/^\d+$/.test(maxRaw)) {
      showToast("error", () => t("advanced.searchMaxResultsInvalid"));
      return;
    }
    const maxResults = Number(maxRaw);
    if (maxResults < 1 || maxResults > 25) {
      showToast("error", () => t("advanced.searchMaxResultsInvalid"));
      return;
    }
    const keyEntered = searchApiKeyDraft().trim();
    const base = baseWebToolsPatch(wt);
    base.searchMaxResults = maxResults;
    base.searchProviders = toSearchPatches(wt.searchProviders, {
      kind: provider.kind,
      enabled: provider.enabled,
      apiKey: keyEntered ? keyEntered : null,
      baseUrl: providerSupportsBaseUrl(provider.kind) ? (searchBaseUrlDraft().trim() || null) : provider.baseUrl ?? null,
      modelId: provider.kind === "byok-model" || provider.kind === "grok" ? (searchModelDraft().trim() || null) : provider.modelId ?? null,
      grokProtocol: provider.kind === "grok" ? searchGrokProtocolDraft() : provider.grokProtocol ?? null,
      grokXSearch: provider.kind === "grok" ? searchGrokXSearchDraft() : provider.grokXSearch,
    });
    await applyWebTools(base, { toastSaved: true, syncSearch: true });
  }

  async function saveFetchConfig() {
    const wt = state()?.webTools;
    if (!wt) return;
    const base = baseWebToolsPatch(wt);
    const keyEntered = fetchApiKeyDraft().trim();
    const urlEntered = fetchBaseUrlDraft().trim() || null;
    if (wt.fetchProvider === "andi") {
      base.fetchAndiApiKey = keyEntered ? keyEntered : null;
      base.fetchAndiBaseUrl = urlEntered;
    } else if (wt.fetchProvider === "jina") {
      base.fetchJinaApiKey = keyEntered ? keyEntered : null;
    } else if (wt.fetchProvider === "firecrawl") {
      base.fetchFirecrawlApiKey = keyEntered ? keyEntered : null;
      base.fetchFirecrawlBaseUrl = urlEntered;
    }
    await applyWebTools(base, { toastSaved: true, syncFetch: true });
  }

  async function changeImageGenMode(mode: ImageGenMode) {
    const ig = state()?.imageGen;
    if (!ig || ig.mode === mode) return;
    await mutate(async () => {
      const imageGen = await props.advanced.updateImageGen({
        mode,
        protocol: ig.protocol,
        credentialSource: ig.credentialSource,
        providerId: ig.providerId ?? null,
        model: ig.model ?? null,
        baseUrl: ig.baseUrl ?? null,
        apiKey: null,
      });
      if (!active) return;
      updateState({ imageGen });
    });
  }

  async function saveImageGen() {
    const ig = state()?.imageGen;
    if (!ig) return;
    const baseUrl = imageBaseUrlDraft().trim() || null;
    const model = imageModelDraft().trim() || null;
    const keyEntered = imageApiKeyDraft().trim();
    const preserveProvider = ig.credentialSource === "provider" && !baseUrl && !keyEntered;
    await mutate(async () => {
      const imageGen = await props.advanced.updateImageGen({
        mode: ig.mode,
        protocol: imageProtocolDraft(),
        credentialSource: preserveProvider ? "provider" : "custom",
        providerId: preserveProvider ? (ig.providerId ?? null) : null,
        model,
        baseUrl: preserveProvider ? null : baseUrl,
        apiKey: keyEntered ? keyEntered : null,
      });
      if (!active) return;
      updateState({ imageGen });
      syncImageGenDraft(imageGen);
    }, { success: () => t("advanced.saved") });
  }

  async function startBackupImport() {
    if (locked()) return;
    busy.set(true);
    try {
      const path = await props.advanced.pickBackupImportPath();
      if (!active || !path) return;
      const initial = await props.advanced.inspectBackup(path, null);
      if (!active) return;
      importTarget.set({ path, initial });
    } catch {
      if (!active) return;
      showToast("error", () => t("advanced.backupInspectFailed"));
    } finally {
      if (active) busy.set(false);
    }
  }

  const fetchHasKey = computed(() => {
    const wt = state()?.webTools;
    if (!wt) return false;
    if (wt.fetchProvider === "andi") return wt.fetchAndiHasKey;
    if (wt.fetchProvider === "jina") return wt.fetchJinaHasKey;
    if (wt.fetchProvider === "firecrawl") return wt.fetchFirecrawlHasKey;
    return false;
  });

  const fetchMaskedKey = computed(() => {
    const wt = state()?.webTools;
    if (!wt) return "";
    if (wt.fetchProvider === "andi") return wt.fetchAndiMaskedKey;
    if (wt.fetchProvider === "jina") return wt.fetchJinaMaskedKey;
    if (wt.fetchProvider === "firecrawl") return wt.fetchFirecrawlMaskedKey;
    return "";
  });

  // Sync drafts if models prop changes nothing; keep effect clean
  effect(() => {
    const current = state();
    if (!current) return;
    const kind = activeSearchKind();
    if (!kind || !current.webTools.searchProviders.some(p => p.kind === kind)) {
      activeSearchKind.set(
        current.webTools.searchProviders.find(p => p.enabled)?.kind
          ?? current.webTools.searchProviders[0]?.kind
          ?? "duckduckgo",
      );
    }
  });

  return (
    <>
      <If when={state()} else={
        <View testID="advanced-empty-card" class={cardClass}>
          <View selectable class={headerClass}>
            <Text role="header" class="text-sm font-semibold text-foreground">{sectionTitle(props.section)}</Text>
          </View>
          <View selectable class="flex-row items-center justify-between gap-3 px-[18px] py-3.5">
            <If when={loading()} else={
              <>
                <Text testID="advanced-load-failed" class="min-w-0 flex-1 text-xs text-muted-foreground">{t("advanced.loadFailed")}</Text>
                <Button
                  testID="advanced-retry"
                  style={{ userSelect: "none" }}
                  disabled={props.blocked || loading()}
                  onPress={() => void reload()}
                  class={compactSubtleButtonClass}
                >
                  <Text class="text-xs font-medium text-foreground">{t("nav.retry")}</Text>
                </Button>
              </>
            }>
              <Text testID="advanced-loading" class="text-xs text-muted-foreground">{t("advanced.loading")}</Text>
            </If>
          </View>
        </View>
      }>
        {snapshot => {
          const harness = () => snapshot().harness;
          const modelsState = () => snapshot().models;
          const webTools = () => snapshot().webTools;
          const imageGen = () => snapshot().imageGen;
          const callStorage = () => snapshot().callStorage;
          const aw = () => harness().agentsWindow;
          const grokCli = () => harness().grokCli;

          const searchProviderItems = () => searchProviderOrder
            .filter(kind => webTools().searchProviders.some(p => p.kind === kind))
            .map(kind => {
              const entry = webTools().searchProviders.find(p => p.kind === kind);
              const prefix = entry?.enabled ? "✓ " : "";
              return { value: kind, title: `${prefix}${searchProviderLabel(kind)}` };
            });

          return (
            <>
              {/* Proxy Port (shown in Proxy & SSH tab) */}
              <If when={props.section === "proxy"}>
                <View testID="advanced-proxy-port-card" class={cardClass}>
                  <View selectable class={headerClass}>
                    <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.proxyPortTitle")}</Text>
                  </View>
                  <View selectable class="px-[18px] py-3.5">
                    <View class="flex-row flex-wrap items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <Text class="text-[13px] font-semibold text-foreground">{t("advanced.preferredPort")}</Text>
                        <Text class="text-xs text-muted-foreground">{t("advanced.preferredPortHint")}</Text>
                      </View>
                      <View style={{ userSelect: "none" }} class="shrink-0 flex-row items-center gap-2">
                        <Input
                          testID="advanced-preferred-port"
                          value={portText()}
                          disabled={locked()}
                          keyboardType="number-pad"
                          autoCorrect={false}
                          autoCapitalize="none"
                          autoComplete="off"
                          placeholder={t("advanced.preferredPortPlaceholder")}
                          accessibilityLabel={t("advanced.preferredPort")}
                          onChange={({ value }) => portText.set(value)}
                          onSubmit={() => void savePreferredPort()}
                          class={`${inputClass} w-28 tabular-nums`}
                        />
                        <Button
                          testID="advanced-preferred-port-save"
                          disabled={locked()}
                          onPress={() => void savePreferredPort()}
                          class={primaryButtonClass}
                        >
                          <Text class="text-xs font-medium text-primary-foreground">{t("advanced.save")}</Text>
                        </Button>
                      </View>
                    </View>
                  </View>
                </View>
              </If>

              {/* Models & Integrations (shown in Models & CLI tab) */}
              <If when={props.section === "models"}>
                <View testID="advanced-proxy-picker-card" class={cardClass}>
                  <View selectable class={headerClass}>
                    <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.modelOptionsTitle")}</Text>
                  </View>
                  <View selectable>
                    <View class="flex-row items-center justify-between gap-4 px-[18px] py-3.5">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <Text class="text-[13px] font-semibold text-foreground">{t("advanced.hideOfficialModels")}</Text>
                        <Text class="text-xs text-muted-foreground">{t("advanced.hideOfficialModelsHint")}</Text>
                    </View>
                    <Switch
                      testID="advanced-hide-official"
                      checked={modelsState().hideOfficialModels}
                      disabled={locked()}
                      accessibilityLabel={t("advanced.hideOfficialModels")}
                      onChange={({ checked }) => void mutate(async () => {
                        const models = await props.advanced.setHideOfficialModels(checked);
                        if (active) updateState({ models });
                      })}
                      hitSlop={5}
                      class={switchClass}
                      trackClass={switchTrackClass}
                      thumbClass={switchThumbClass}
                    />
                  </View>
                  <View class="h-px bg-border" />
                  <View class="flex-row flex-wrap items-center justify-between gap-4 px-[18px] py-3.5">
                    <View class="min-w-0 flex-1 gap-0.5">
                      <Text class="text-[13px] font-semibold text-foreground">{t("advanced.subagentMode")}</Text>
                      <Text class="text-xs text-muted-foreground">{t("advanced.subagentModeHint")}</Text>
                    </View>
                    <SegmentedControl<SubagentMode>
                      testID="advanced-subagent-mode"
                      accessibilityLabel={t("advanced.subagentMode")}
                      value={modelsState().subagentMode}
                      disabled={locked()}
                      options={[
                        { value: "sync", label: () => t("advanced.subagentSync") },
                        { value: "async", label: () => t("advanced.subagentAsync") },
                      ]}
                      onChange={mode => void mutate(async () => {
                        const models = await props.advanced.setSubagentMode(mode);
                        if (active) updateState({ models });
                      })}
                    />
                  </View>
                  <View class="h-px bg-border" />
                  <View class="flex-row flex-wrap items-center justify-between gap-4 px-[18px] py-3.5">
                    <View class="min-w-0 flex-1 gap-0.5">
                      <Text class="text-[13px] font-semibold text-foreground">{t("advanced.autoReviewModel")}</Text>
                      <Text class="text-xs text-muted-foreground">{t("advanced.autoReviewModelHint")}</Text>
                    </View>
                    <ModelPickerSelect
                      testID="advanced-auto-review-model"
                      accessibilityLabel={t("advanced.autoReviewModel")}
                      value={modelsState().autoReviewModel}
                      models={props.models}
                      emptyLabel={t("advanced.modelDisabled")}
                      emptySentinel={OFF_SENTINEL}
                      disabled={locked()}
                      onChange={modelId => void mutate(async () => {
                        const models = await props.advanced.setAutoReviewModel(modelId);
                        if (active) updateState({ models });
                      })}
                    />
                  </View>
                  <View class="h-px bg-border" />
                  <View class="flex-row flex-wrap items-center justify-between gap-4 px-[18px] py-3.5">
                    <View class="min-w-0 flex-1 gap-0.5">
                      <Text class="text-[13px] font-semibold text-foreground">{t("advanced.commitMessageModel")}</Text>
                      <Text class="text-xs text-muted-foreground">{t("advanced.commitMessageModelHint")}</Text>
                    </View>
                    <ModelPickerSelect
                      testID="advanced-commit-message-model"
                      accessibilityLabel={t("advanced.commitMessageModel")}
                      value={modelsState().commitMessageModel}
                      models={props.models}
                      emptyLabel={t("advanced.modelDisabled")}
                      emptySentinel={OFF_SENTINEL}
                      disabled={locked()}
                      onChange={modelId => void mutate(async () => {
                        const models = await props.advanced.setCommitMessageModel(modelId);
                        if (active) updateState({ models });
                      })}
                    />
                  </View>
                </View>
              </View>

              {/* 2. Agents Window & Grok CLI */}
              <View testID="advanced-integrations-card" class={cardClass}>
                <View selectable class={headerClass}>
                  <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.integrationsTitle")}</Text>
                  <Button
                    testID="advanced-integrations-refresh"
                    style={{ userSelect: "none" }}
                    disabled={locked()}
                    accessibilityLabel={t("advanced.refresh")}
                    onPress={() => void reload()}
                    class={compactSubtleButtonClass}
                  >
                    <Text class="text-xs font-medium text-foreground">{t("advanced.refresh")}</Text>
                  </Button>
                </View>
                <View selectable>
                  <View class="gap-2.5 px-[18px] py-3.5">
                    <View class="flex-row items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <View class="flex-row flex-wrap items-center gap-2">
                          <Text class="text-[13px] font-semibold text-foreground">{t("advanced.agentsWindow")}</Text>
                          <Text testID="advanced-agents-window-status" role="text" class={agentsWindowStatusClass(aw().state)}>
                            {agentsWindowStatusLabel(aw().state)}
                          </Text>
                        </View>
                        <Text class="text-xs text-muted-foreground">{t("advanced.agentsWindowHint")}</Text>
                      </View>
                      <View style={{ userSelect: "none" }} class="shrink-0 flex-row items-center gap-2">
                        <If when={aw().state === "outdated"}>
                          <Button
                            testID="advanced-agents-window-update"
                            disabled={locked()}
                            onPress={() => {
                              const epoch = applyEpoch;
                              void mutate(async () => {
                                const next = await props.advanced.setAgentsWindowEnabled(true);
                                if (active) applyAgentsHarnessResult(next, epoch, true);
                              }, {
                                error: agentsWindowErrorMessage,
                                onError: error => onAgentsWindowError(error, epoch),
                              });
                            }}
                            class={compactPrimaryButtonClass}
                          >
                            <Text class="text-xs font-medium text-primary-foreground">{t("advanced.agentsWindowUpdate")}</Text>
                          </Button>
                        </If>
                        <Switch
                          testID="advanced-agents-window-toggle"
                          checked={aw().state === "enabled" || aw().state === "outdated"}
                          disabled={locked() || aw().state === "notFound" || aw().state === "unreadable"}
                          accessibilityLabel={t("advanced.agentsWindow")}
                          onChange={({ checked }) => {
                            const epoch = applyEpoch;
                            void mutate(async () => {
                              const next = await props.advanced.setAgentsWindowEnabled(checked);
                              if (active) applyAgentsHarnessResult(next, epoch, checked);
                            }, {
                              error: agentsWindowErrorMessage,
                              onError: error => onAgentsWindowError(error, epoch),
                            });
                          }}
                          hitSlop={5}
                          class={switchClass}
                          trackClass={switchTrackClass}
                          thumbClass={switchThumbClass}
                        />
                      </View>
                    </View>
                    <If when={aw().state === "overwritten"}>
                      <View
                        testID="advanced-agents-window-overwritten-notice"
                        class="flex-row flex-wrap items-center justify-between gap-2.5 rounded-lg border border-chart-output/45 bg-chart-output/10 px-3 py-2"
                      >
                        <Text class="min-w-0 flex-1 text-xs font-medium text-foreground">
                          {t("advanced.agentsWindowOverwrittenNotice")}
                        </Text>
                        <View style={{ userSelect: "none" }} class="shrink-0 flex-row items-center gap-2">
                          <Button
                            testID="advanced-agents-window-dismiss"
                            disabled={locked()}
                            onPress={() => {
                              const epoch = applyEpoch;
                              void mutate(async () => {
                                const next = await props.advanced.setAgentsWindowEnabled(false);
                                if (active) applyAgentsHarnessResult(next, epoch, false);
                              }, {
                                error: agentsWindowErrorMessage,
                                onError: error => onAgentsWindowError(error, epoch),
                              });
                            }}
                            class={compactSubtleButtonClass}
                          >
                            <Text class="text-xs font-medium text-foreground">{t("advanced.agentsWindowDismiss")}</Text>
                          </Button>
                          <Button
                            testID="advanced-agents-window-reenable"
                            disabled={locked()}
                            onPress={() => {
                              const epoch = applyEpoch;
                              void mutate(async () => {
                                const next = await props.advanced.setAgentsWindowEnabled(true);
                                if (active) applyAgentsHarnessResult(next, epoch, true);
                              }, {
                                error: agentsWindowErrorMessage,
                                onError: error => onAgentsWindowError(error, epoch),
                              });
                            }}
                            class={compactPrimaryButtonClass}
                          >
                            <Text class="text-xs font-medium text-primary-foreground">{t("advanced.agentsWindowReenable")}</Text>
                          </Button>
                        </View>
                      </View>
                    </If>
                    <If when={showAgentsWindowRestartHint() && aw().state === "enabled"}>
                      <View testID="advanced-agents-window-restart-hint" class="rounded-lg border border-primary/25 bg-accent/60 px-3 py-2">
                        <Text role="text" accessibilityLiveRegion="polite" class="text-xs font-medium text-primary">
                          {t("advanced.agentsWindowRestartHint")}
                        </Text>
                      </View>
                    </If>
                    <If when={aw().pendingAction === "apply" && (!liveCaReady() || harness().ca !== "ready") && isActionableApplyState(aw().state)}>
                      <Text testID="advanced-agents-window-ca-required" class="text-xs text-muted-foreground">
                        {t("cursorProxy.diagAgentsCaRequired")}
                      </Text>
                    </If>
                    <If when={(() => {
                      const pending = aw().pendingAction;
                      if (pending === "restore") {
                        return (aw().state === "enabled" || aw().state === "outdated") ? "restore" as const : null;
                      }
                      if (pending === "apply") {
                        return harness().ca === "ready" && liveCaReady() && applyGuidanceVerified() && isActionableApplyState(aw().state)
                          ? "apply" as const
                          : null;
                      }
                      return null;
                    })()}>
                      {pending => (
                        <View class="gap-2">
                          <Text class="text-xs text-muted-foreground">
                            {t(pending() === "apply" ? "advanced.agentsWindowPendingApply" : "advanced.agentsWindowPendingRestore")}
                          </Text>
                          <If when={aw().manualCommand}>
                            {command => (
                              <SelectableCommand
                                testID="advanced-agents-window-cmd"
                                command={command()}
                                disabled={locked() || (pending() === "apply" && (!liveCaReady() || harness().ca !== "ready" || !applyGuidanceVerified()))}
                              />
                            )}
                          </If>
                          <View style={{ userSelect: "none" }} class="flex-row flex-wrap items-center gap-2">
                            <If when={aw().canRunInTerminal}>
                              <Button
                                testID="advanced-agents-window-run"
                                disabled={locked() || (pending() === "apply" && (!liveCaReady() || harness().ca !== "ready" || !applyGuidanceVerified()))}
                                onPress={() => {
                                  const kind = pending();
                                  if (kind === "apply" && (!liveCaReady() || harness().ca !== "ready" || !applyGuidanceVerified())) return;
                                  const epoch = applyEpoch;
                                  void mutate(async () => {
                                    const next = await props.advanced.runAgentsWindowCommand();
                                    if (active) applyAgentsHarnessResult(next, epoch, kind === "apply");
                                  }, {
                                    error: agentsWindowErrorMessage,
                                    onError: error => onAgentsWindowError(error, epoch),
                                  });
                                }}
                                class={compactPrimaryButtonClass}
                              >
                                <Text class="text-xs font-medium text-primary-foreground">{t("advanced.runInTerminal")}</Text>
                              </Button>
                            </If>
                            <If when={aw().canOpenAppManagement}>
                              <Button
                                testID="advanced-agents-window-app-mgmt"
                                disabled={locked() || (pending() === "apply" && (!liveCaReady() || harness().ca !== "ready" || !applyGuidanceVerified()))}
                                onPress={() => {
                                  if (pending() === "apply" && (!liveCaReady() || harness().ca !== "ready" || !applyGuidanceVerified())) return;
                                  void mutate(async () => {
                                    await props.advanced.openAppManagementSettings();
                                  }, { error: () => t("advanced.actionFailed"), notifyParent: false });
                                }}
                                class={compactSubtleButtonClass}
                              >
                                <Text class="text-xs font-medium text-foreground">{t("advanced.openAppManagement")}</Text>
                              </Button>
                            </If>
                          </View>
                        </View>
                      )}
                    </If>
                  </View>
                  <View class="h-px bg-border" />
                  <View class="gap-2.5 px-[18px] py-3.5">
                    <View class="flex-row items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <View class="flex-row flex-wrap items-center gap-2">
                          <Text class="text-[13px] font-semibold text-foreground">{t("advanced.grokCli")}</Text>
                          <Text
                            testID="advanced-grok-cli-status"
                            role="text"
                            class={grokCli().installed ? "text-xs font-medium text-primary" : "text-xs text-muted-foreground"}
                          >
                            {t(!grokCli().supported
                              ? "advanced.grokCliUnsupported"
                              : grokCli().installed ? "advanced.grokCliInstalled" : "advanced.grokCliNotInstalled")}
                          </Text>
                        </View>
                        <Text class="text-xs text-muted-foreground">{t("advanced.grokCliHint")}</Text>
                        <If when={grokCli().directOverride}>
                          <Text class="text-xs text-destructive">{t("advanced.grokCliDirectOverride")}</Text>
                        </If>
                      </View>
                      <If when={grokCli().supported}>
                        <Switch
                          testID="advanced-grok-cli-toggle"
                          checked={grokCli().installed}
                          disabled={locked()}
                          accessibilityLabel={t("advanced.grokCli")}
                          onChange={({ checked }) => void mutate(async () => {
                            const next = await props.advanced.setGrokCliEnabled(checked);
                            if (active) updateState({ harness: next });
                          }, { error: () => t("advanced.actionFailed") })}
                          hitSlop={5}
                          class={switchClass}
                          trackClass={switchTrackClass}
                          thumbClass={switchThumbClass}
                        />
                      </If>
                    </View>
                    <If when={grokCli().installed && grokCli().command}>
                      <SelectableCommand testID="advanced-grok-cli-cmd" command={grokCli().command} disabled={locked()} />
                    </If>
                  </View>
                </View>
              </View>
              </If>

              {/* 3. Tools (shown in Tools tab) */}
              <If when={props.section === "tools"}>
              <View testID="advanced-tools-storage-card" class={cardClass}>
                <View selectable class={headerClass}>
                  <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.toolsTitle")}</Text>
                </View>
                <View selectable>
                  {/* WebSearch */}
                  <View class="gap-2.5 px-[18px] py-3.5">
                    <View class="flex-row flex-wrap items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <Text class="text-[13px] font-semibold text-foreground">{t("advanced.webSearch")}</Text>
                        <Text class="text-xs text-muted-foreground">{t("advanced.webSearchHint")}</Text>
                      </View>
                      <SegmentedControl<WebToolMode>
                        testID="advanced-web-search-mode"
                        accessibilityLabel={t("advanced.webSearch")}
                        value={webTools().searchMode}
                        disabled={locked()}
                        options={[
                          { value: "upstream", label: () => t("advanced.modeUpstream") },
                          { value: "local", label: () => t("advanced.modeLocal") },
                        ]}
                        onChange={searchMode => {
                          const patch = baseWebToolsPatch(webTools());
                          patch.searchMode = searchMode;
                          void applyWebTools(patch);
                        }}
                      />
                    </View>
                    <If when={webTools().searchMode === "local" ? activeSearchProvider() : undefined}>
                      {provider => (
                        <View class="gap-2.5 rounded-lg border border-border bg-muted/35 p-3">
                          <View class="flex-row flex-wrap items-center gap-3">
                            <View class="flex-row items-center gap-2">
                              <Text class="text-xs font-medium text-muted-foreground">{t("advanced.searchProvider")}</Text>
                              <Select
                                accessibilityLabel={t("advanced.searchProvider")}
                                disabled={locked()}
                                items={searchProviderItems()}
                                value={provider().kind}
                                onChange={({ value }) => {
                                  if (value) selectSearchProvider(value as SearchProviderKind);
                                }}
                                cover={false}
                                offset={4}
                                popupClass={selectPopupClass}
                                itemClass={selectItemClass}
                                trigger={
                                  <View testID="advanced-search-provider" class="h-8 w-[184px] cursor-pointer flex-row items-center gap-2 rounded-lg border border-border bg-background px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
                                    <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{searchProviderLabel(provider().kind)}</Text>
                                    <Image src={downIcon} class="size-3.5 shrink-0" style={{ tintColor: token("muted-foreground") }} />
                                  </View>
                                }
                              />
                            </View>
                            <View class="flex-row items-center gap-2">
                              <Text class="text-xs font-medium text-muted-foreground">{t("advanced.searchProviderEnabled")}</Text>
                              <Switch
                                testID="advanced-search-provider-enabled"
                                checked={provider().enabled}
                                disabled={locked()}
                                accessibilityLabel={t("advanced.searchProviderEnabled")}
                                onChange={({ checked }) => {
                                  const patch = baseWebToolsPatch(webTools());
                                  patch.searchProviders = toSearchPatches(webTools().searchProviders, {
                                    kind: provider().kind,
                                    enabled: checked,
                                  });
                                  void applyWebTools(patch);
                                }}
                                hitSlop={5}
                                class={switchClass}
                                trackClass={switchTrackClass}
                                thumbClass={switchThumbClass}
                              />
                            </View>
                            <View class="flex-row items-center gap-2">
                              <Text class="text-xs font-medium text-muted-foreground">{t("advanced.searchParallel")}</Text>
                              <Switch
                                testID="advanced-search-parallel"
                                checked={webTools().searchParallel}
                                disabled={locked()}
                                accessibilityLabel={t("advanced.searchParallel")}
                                onChange={({ checked }) => {
                                  const patch = baseWebToolsPatch(webTools());
                                  patch.searchParallel = checked;
                                  void applyWebTools(patch);
                                }}
                                hitSlop={5}
                                class={switchClass}
                                trackClass={switchTrackClass}
                                thumbClass={switchThumbClass}
                              />
                            </View>
                          </View>
                          <View class="flex-row flex-wrap items-end gap-2.5">
                            <View class="w-24 gap-1">
                              <Text class="text-xs font-medium text-foreground">{t("advanced.searchMaxResults")}</Text>
                              <Input
                                testID="advanced-search-max-results"
                                value={searchMaxResultsText()}
                                disabled={locked()}
                                keyboardType="number-pad"
                                autoCorrect={false}
                                autoCapitalize="none"
                                accessibilityLabel={t("advanced.searchMaxResults")}
                                onChange={({ value }) => searchMaxResultsText.set(value)}
                                class={`${inputClass} tabular-nums`}
                              />
                            </View>
                            <If when={provider().kind === "byok-model"}>
                              <View class="gap-1">
                                <Text class="text-xs font-medium text-foreground">{t("advanced.searchModel")}</Text>
                                <ModelPickerSelect
                                  testID="advanced-search-byok-model"
                                  accessibilityLabel={t("advanced.searchModel")}
                                  value={searchModelDraft() || null}
                                  models={props.models}
                                  emptyLabel={t("advanced.searchFollowSession")}
                                  emptySentinel={SESSION_MODEL_SENTINEL}
                                  disabled={locked()}
                                  onChange={id => searchModelDraft.set(id ?? "")}
                                />
                              </View>
                            </If>
                            <If when={providerSupportsKey(provider().kind)}>
                              <View class="min-w-[180px] flex-1 gap-1">
                                <Text class="text-xs font-medium text-foreground">{t("advanced.searchApiKey")}</Text>
                                <Input
                                  testID="advanced-search-api-key"
                                  value={searchApiKeyDraft()}
                                  disabled={locked()}
                                  masked
                                  autoComplete="off"
                                  autoCorrect={false}
                                  autoCapitalize="none"
                                  placeholder={provider().hasApiKey
                                    ? t("advanced.searchApiKeyKeep", { masked: provider().maskedApiKey || "****" })
                                    : t("advanced.searchApiKeyPlaceholder")}
                                  accessibilityLabel={t("advanced.searchApiKey")}
                                  onChange={({ value }) => searchApiKeyDraft.set(value)}
                                  class={inputClass}
                                />
                              </View>
                            </If>
                            <If when={providerSupportsBaseUrl(provider().kind)}>
                              <View class="min-w-[180px] flex-1 gap-1">
                                <Text class="text-xs font-medium text-foreground">{t("advanced.searchBaseUrl")}</Text>
                                <Input
                                  testID="advanced-search-base-url"
                                  value={searchBaseUrlDraft()}
                                  disabled={locked()}
                                  autoComplete="off"
                                  autoCorrect={false}
                                  autoCapitalize="none"
                                  placeholder="https://..."
                                  accessibilityLabel={t("advanced.searchBaseUrl")}
                                  onChange={({ value }) => searchBaseUrlDraft.set(value)}
                                  class={inputClass}
                                />
                              </View>
                            </If>
                            <If when={provider().kind === "grok"}>
                              <View class="w-40 gap-1">
                                <Text class="text-xs font-medium text-foreground">{t("advanced.searchGrokModel")}</Text>
                                <Input
                                  testID="advanced-search-grok-model"
                                  value={searchModelDraft()}
                                  disabled={locked()}
                                  autoComplete="off"
                                  autoCorrect={false}
                                  autoCapitalize="none"
                                  placeholder="grok-4-1-fast"
                                  accessibilityLabel={t("advanced.searchGrokModel")}
                                  onChange={({ value }) => searchModelDraft.set(value)}
                                  class={inputClass}
                                />
                              </View>
                            </If>
                          </View>
                          <View class="flex-row flex-wrap items-center justify-between gap-2">
                            <View class="flex-row flex-wrap items-center gap-3">
                              <If when={provider().kind === "grok"}>
                                <SegmentedControl<GrokSearchProtocol>
                                  testID="advanced-search-grok-protocol"
                                  accessibilityLabel={t("advanced.searchGrokProtocol")}
                                  value={searchGrokProtocolDraft()}
                                  disabled={locked()}
                                  options={[
                                    { value: "responses", label: () => "Responses" },
                                    { value: "chat-completions", label: () => "Chat" },
                                  ]}
                                  onChange={searchGrokProtocolDraft.set}
                                />
                                <View class="flex-row items-center gap-2">
                                  <Text class="text-xs text-muted-foreground">{t("advanced.searchGrokXSearch")}</Text>
                                  <Switch
                                    testID="advanced-search-grok-x"
                                    checked={searchGrokXSearchDraft()}
                                    disabled={locked()}
                                    accessibilityLabel={t("advanced.searchGrokXSearch")}
                                    onChange={({ checked }) => searchGrokXSearchDraft.set(checked)}
                                    hitSlop={5}
                                    class={switchClass}
                                    trackClass={switchTrackClass}
                                    thumbClass={switchThumbClass}
                                  />
                                </View>
                              </If>
                            </View>
                            <Button
                              testID="advanced-search-save"
                              style={{ userSelect: "none" }}
                              disabled={locked()}
                              onPress={() => void saveSearchConfig()}
                              class={compactPrimaryButtonClass}
                            >
                              <Text class="text-xs font-medium text-primary-foreground">{t("advanced.save")}</Text>
                            </Button>
                          </View>
                        </View>
                      )}
                    </If>
                  </View>
                  <View class="h-px bg-border" />

                  {/* WebFetch */}
                  <View class="gap-2.5 px-[18px] py-3.5">
                    <View class="flex-row flex-wrap items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <Text class="text-[13px] font-semibold text-foreground">{t("advanced.webFetch")}</Text>
                        <Text class="text-xs text-muted-foreground">{t("advanced.webFetchHint")}</Text>
                      </View>
                      <View style={{ userSelect: "none" }} class="flex-row flex-wrap items-center gap-2">
                        <If when={webTools().fetchMode === "local"}>
                          <Select
                            accessibilityLabel={t("advanced.fetchProvider")}
                            disabled={locked()}
                            items={fetchProviders.map(kind => ({ value: kind, title: fetchProviderLabel(kind) }))}
                            value={webTools().fetchProvider}
                            onChange={({ value }) => {
                              if (!value || value === webTools().fetchProvider) return;
                              const patch = baseWebToolsPatch(webTools());
                              patch.fetchProvider = value as FetchProviderKind;
                              void applyWebTools(patch, { syncFetch: true });
                            }}
                            cover={false}
                            offset={4}
                            popupClass={selectPopupClass}
                            itemClass={selectItemClass}
                            trigger={
                              <View testID="advanced-fetch-provider" class="h-8 w-[164px] cursor-pointer flex-row items-center gap-2 rounded-lg border border-border bg-background px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
                                <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{fetchProviderLabel(webTools().fetchProvider)}</Text>
                                <Image src={downIcon} class="size-3.5 shrink-0" style={{ tintColor: token("muted-foreground") }} />
                              </View>
                            }
                          />
                        </If>
                        <SegmentedControl<WebToolMode>
                          testID="advanced-web-fetch-mode"
                          accessibilityLabel={t("advanced.webFetch")}
                          value={webTools().fetchMode}
                          disabled={locked()}
                          options={[
                            { value: "upstream", label: () => t("advanced.modeUpstream") },
                            { value: "local", label: () => t("advanced.modeLocal") },
                          ]}
                          onChange={fetchMode => {
                            const patch = baseWebToolsPatch(webTools());
                            patch.fetchMode = fetchMode;
                            void applyWebTools(patch);
                          }}
                        />
                      </View>
                    </View>
                    <If when={webTools().fetchMode === "local" && webTools().fetchProvider !== "builtin"}>
                      <View class="flex-row flex-wrap items-end gap-2.5 rounded-lg border border-border bg-muted/35 p-3">
                        <View class="min-w-[180px] flex-1 gap-1">
                          <Text class="text-xs font-medium text-foreground">{t("advanced.searchApiKey")}</Text>
                          <Input
                            testID="advanced-fetch-api-key"
                            value={fetchApiKeyDraft()}
                            disabled={locked()}
                            masked
                            autoComplete="off"
                            autoCorrect={false}
                            autoCapitalize="none"
                            placeholder={fetchHasKey()
                              ? t("advanced.searchApiKeyKeep", { masked: fetchMaskedKey() || "****" })
                              : t("advanced.searchApiKeyPlaceholder")}
                            accessibilityLabel={t("advanced.searchApiKey")}
                            onChange={({ value }) => fetchApiKeyDraft.set(value)}
                            class={inputClass}
                          />
                        </View>
                        <If when={webTools().fetchProvider === "andi" || webTools().fetchProvider === "firecrawl"}>
                          <View class="min-w-[180px] flex-1 gap-1">
                            <Text class="text-xs font-medium text-foreground">{t("advanced.searchBaseUrl")}</Text>
                            <Input
                              testID="advanced-fetch-base-url"
                              value={fetchBaseUrlDraft()}
                              disabled={locked()}
                              autoComplete="off"
                              autoCorrect={false}
                              autoCapitalize="none"
                              placeholder="https://..."
                              accessibilityLabel={t("advanced.searchBaseUrl")}
                              onChange={({ value }) => fetchBaseUrlDraft.set(value)}
                              class={inputClass}
                            />
                          </View>
                        </If>
                        <Button
                          testID="advanced-fetch-save"
                          style={{ userSelect: "none" }}
                          disabled={locked()}
                          onPress={() => void saveFetchConfig()}
                          class={primaryButtonClass}
                        >
                          <Text class="text-xs font-medium text-primary-foreground">{t("advanced.save")}</Text>
                        </Button>
                      </View>
                    </If>
                  </View>
                  <View class="h-px bg-border" />

                  {/* ImageGen */}
                  <View class="gap-2.5 px-[18px] py-3.5">
                    <View class="flex-row flex-wrap items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <Text class="text-[13px] font-semibold text-foreground">{t("advanced.imageGen")}</Text>
                        <Text class="text-xs text-muted-foreground">{t("advanced.imageGenHint")}</Text>
                      </View>
                      <SegmentedControl<ImageGenMode>
                        testID="advanced-image-gen-mode"
                        accessibilityLabel={t("advanced.imageGen")}
                        value={imageGen().mode}
                        disabled={locked()}
                        options={[
                          { value: "upstream", label: () => t("advanced.modeUpstream") },
                          { value: "local", label: () => t("advanced.imageGenCustom") },
                        ]}
                        onChange={mode => void changeImageGenMode(mode)}
                      />
                    </View>
                    <If when={imageGen().mode === "local"}>
                      <View class="gap-2.5 rounded-lg border border-border bg-muted/35 p-3">
                        <View class="flex-row flex-wrap items-center justify-between gap-2">
                          <Text class="text-xs font-medium text-muted-foreground">{t("advanced.imageGenProtocol")}</Text>
                          <SegmentedControl<ImageGenProtocol>
                            testID="advanced-image-gen-protocol"
                            accessibilityLabel={t("advanced.imageGenProtocol")}
                            value={imageProtocolDraft()}
                            disabled={locked()}
                            options={[
                              { value: "openai-images", label: () => t("advanced.imageGenOpenAi") },
                              { value: "gemini", label: () => t("advanced.imageGenGemini") },
                            ]}
                            onChange={imageProtocolDraft.set}
                          />
                        </View>
                        <View class="flex-row flex-wrap items-end gap-2.5">
                          <View class="min-w-[180px] flex-1 gap-1">
                            <Text class="text-xs font-medium text-foreground">{t("advanced.imageGenBaseUrl")}</Text>
                            <Input
                              testID="advanced-image-gen-base-url"
                              value={imageBaseUrlDraft()}
                              disabled={locked()}
                              autoComplete="off"
                              autoCorrect={false}
                              autoCapitalize="none"
                              placeholder="https://api.openai.com/v1"
                              accessibilityLabel={t("advanced.imageGenBaseUrl")}
                              onChange={({ value }) => imageBaseUrlDraft.set(value)}
                              class={inputClass}
                            />
                          </View>
                          <View class="w-40 gap-1">
                            <Text class="text-xs font-medium text-foreground">{t("advanced.imageGenModel")}</Text>
                            <Input
                              testID="advanced-image-gen-model"
                              value={imageModelDraft()}
                              disabled={locked()}
                              autoComplete="off"
                              autoCorrect={false}
                              autoCapitalize="none"
                              placeholder="gpt-image-1"
                              accessibilityLabel={t("advanced.imageGenModel")}
                              onChange={({ value }) => imageModelDraft.set(value)}
                              class={inputClass}
                            />
                          </View>
                          <View class="min-w-[160px] flex-1 gap-1">
                            <Text class="text-xs font-medium text-foreground">{t("advanced.searchApiKey")}</Text>
                            <Input
                              testID="advanced-image-gen-api-key"
                              value={imageApiKeyDraft()}
                              disabled={locked()}
                              masked
                              autoComplete="off"
                              autoCorrect={false}
                              autoCapitalize="none"
                              placeholder={imageGen().hasApiKey
                                ? t("advanced.searchApiKeyKeep", { masked: imageGen().maskedApiKey || "****" })
                                : t("advanced.searchApiKeyPlaceholder")}
                              accessibilityLabel={t("advanced.searchApiKey")}
                              onChange={({ value }) => imageApiKeyDraft.set(value)}
                              class={inputClass}
                            />
                          </View>
                          <Button
                            testID="advanced-image-gen-save"
                            style={{ userSelect: "none" }}
                            disabled={locked()}
                            onPress={() => void saveImageGen()}
                            class={primaryButtonClass}
                          >
                            <Text class="text-xs font-medium text-primary-foreground">{t("advanced.save")}</Text>
                          </Button>
                        </View>
                      </View>
                    </If>
                  </View>
                </View>
              </View>
              </If>

              {/* 4. Data & Backup (shown in Data & Backup tab) */}
              <If when={props.section === "data"}>
              <View testID="advanced-call-storage-card" class={cardClass}>
                <View selectable class={headerClass}>
                  <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.callStorageTitle")}</Text>
                </View>
                <View selectable>
                  {/* Call Detailed & Storage */}
                  <View class="gap-2.5 px-[18px] py-3.5">
                    <View class="flex-row items-center justify-between gap-4">
                      <View class="min-w-0 flex-1 gap-0.5">
                        <Text class="text-[13px] font-semibold text-foreground">{t("advanced.callDetailed")}</Text>
                        <Text class="text-xs text-muted-foreground">{t("advanced.callDetailedHint")}</Text>
                      </View>
                      <Switch
                        testID="advanced-call-detailed"
                        checked={snapshot().callDetailed}
                        disabled={locked()}
                        accessibilityLabel={t("advanced.callDetailed")}
                        onChange={({ checked }) => void mutate(async () => {
                          const next = await props.advanced.setCallDetailed(checked);
                          if (active) updateState({ callDetailed: next.detailed, callStorage: next.storage });
                        })}
                        hitSlop={5}
                        class={switchClass}
                        trackClass={switchTrackClass}
                        thumbClass={switchThumbClass}
                      />
                    </View>
                    <View class="flex-row flex-wrap items-center justify-between gap-2">
                      <Text testID="advanced-call-storage-summary" class="text-xs tabular-nums text-muted-foreground">
                        {t("advanced.callStorageSummary", {
                          calls: count(callStorage().callCount),
                          requests: count(callStorage().requestCount),
                          chunks: count(callStorage().chunkCount),
                        })}
                      </Text>
                      <View style={{ userSelect: "none" }} class="flex-row items-center gap-2">
                        <Button
                          testID="advanced-clear-call-details"
                          disabled={locked() || (callStorage().requestCount === 0 && callStorage().chunkCount === 0)}
                          onPress={() => void mutate(async () => {
                            const next = await props.advanced.clearCallDetails();
                            if (active) updateState({ callDetailed: next.detailed, callStorage: next.storage });
                          }, { success: () => t("advanced.clearDetailsDone") })}
                          class={compactSubtleButtonClass}
                        >
                          <Text class="text-xs font-medium text-foreground">{t("advanced.clearCallDetails")}</Text>
                        </Button>
                        <Button
                          testID="advanced-clear-all-calls"
                          disabled={locked() || callStorage().callCount === 0}
                          onPress={() => clearAllConfirmOpen.set(true)}
                          class={compactDangerButtonClass}
                        >
                          <Text class="text-xs font-medium text-destructive">{t("advanced.clearAllCalls")}</Text>
                        </Button>
                      </View>
                    </View>
                  </View>
                </View>
              </View>

              {/* Configuration Backup */}
              <View testID="advanced-backup-card" class={cardClass}>
                <View selectable class={headerClass}>
                  <Text role="header" class="text-sm font-semibold text-foreground">{t("advanced.backupTitle")}</Text>
                </View>
                <View selectable class="flex-row flex-wrap items-center justify-between gap-4 px-[18px] py-3.5">
                  <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{t("advanced.backupHint")}</Text>
                  <View style={{ userSelect: "none" }} class="shrink-0 flex-row items-center gap-2">
                    <Button
                      testID="advanced-backup-export"
                      disabled={locked()}
                      onPress={() => exportDialogOpen.set(true)}
                      class={subtleButtonClass}
                    >
                      <Text class="text-xs font-medium text-foreground">{t("advanced.backupExport")}</Text>
                    </Button>
                    <Button
                      testID="advanced-backup-import"
                      disabled={locked()}
                      onPress={() => void startBackupImport()}
                      class={subtleButtonClass}
                    >
                      <Text class="text-xs font-medium text-foreground">{t("advanced.backupImport")}</Text>
                    </Button>
                  </View>
                </View>
              </View>
              </If>
            </>
          );
        }}
      </If>
      <If when={clearAllConfirmOpen()}>
        <ClearAllCallsDialog
          busy={locked()}
          confirm={() => void mutate(async () => {
            const next = await props.advanced.clearAllCalls();
            if (active) {
              updateState({ callDetailed: next.detailed, callStorage: next.storage });
              clearAllConfirmOpen.set(false);
            }
          }, { success: () => t("advanced.clearAllDone") })}
          close={() => clearAllConfirmOpen.set(false)}
        />
      </If>
      <If when={exportDialogOpen() ? state() : undefined}>
        {snapshot => (
          <ExportBackupDialog
            advanced={props.advanced}
            snapshot={snapshot()}
            close={() => exportDialogOpen.set(false)}
          />
        )}
      </If>
      <If when={importTarget()}>
        {target => (
          <ImportBackupDialog
            advanced={props.advanced}
            path={target().path}
            initial={target().initial}
            onImported={async () => {
              await reload();
              props.onMutated?.();
            }}
            close={() => importTarget.set(undefined)}
          />
        )}
      </If>
    </>
  );
}
