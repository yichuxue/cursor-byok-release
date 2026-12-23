import type { ChannelRow, DesktopGateway, ModelRow, ModelTestReceipt } from "../shell/GatewayTypes";
import { cleanup, computed, Image, Scroll, signal, Text, token, View, type InputRef } from "nsh";
import { Button, Dialog, Input, Switch, Table, TableBody, TableCell, TableHead, TableHeader, TableRow, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import addIcon from "../../assets/mdi/add.svg";
import checkIcon from "../../assets/mdi/check.svg";
import claudeIcon from "../../assets/mdi/claude.svg";
import closeIcon from "../../assets/mdi/close.svg";
import downIcon from "../../assets/mdi/chevron-down.svg";
import editIcon from "../../assets/mdi/edit.svg";
import openAiIcon from "../../assets/mdi/open-ai.svg";
import providerIcon from "../../assets/mdi/provider.svg";
import searchIcon from "../../assets/mdi/search.svg";
import settingsIcon from "../../assets/mdi/settings.svg";
import rightIcon from "../../assets/mdi/chevron-right.svg";
import trashIcon from "../../assets/mdi/trash.svg";
import type { CredentialIssue } from "../ui/GatewayError";
import { ToastViewport } from "../ui/Toast";
import { isChannelEnabled, isModelEnabled, modelSetup } from "./ChannelAccess";
import { ChannelForm, type SaveChannel } from "./ChannelForm";
import type { LimitsActions } from "./ModelLimitsForm";
import type { PricingActions } from "./ModelPricingForm";
import { protocolLabel } from "./ModelProtocol";
import { ModelSettingsForm, type ModelSettingsTarget } from "./ModelSettingsForm";

export type ModelTestOutcome = {
  status: "queued" | "testing" | "ok" | "failed" | "cancelled";
  testVersion: string;
  durationMs?: number;
  receipt?: ModelTestReceipt;
  issue?: CredentialIssue;
  detail?: string;
};

export interface ModelTesting {
  firstUse(): boolean;
  blocked(): boolean;
  batchRunning(): boolean;
  batchChannelId(): string | null;
  isRunning(id: string): boolean;
  isStopping(id: string): boolean;
  canTest(id: string): boolean;
  stopping(): boolean;
  progress(): { done: number; total: number };
  results(): ReadonlyMap<string, ModelTestOutcome>;
  startSingle(model: ModelRow): void;
  startBatch(models: ModelRow[], channelId?: string): void;
  stopOne(id: string): void;
  stop(): void;
}

export function createModelFilters() {
  const search = signal("");
  const collapsed = signal(new Set<string>());
  function reset() {
    search.set("");
    collapsed.set(new Set());
  }
  return { search, collapsed, reset };
}

export type DeleteTarget =
  | { kind: "channel"; id: string; revision: string; name: string }
  | { kind: "model"; id: string; revision?: string; name: string };

export function createModelView(filters: ReturnType<typeof createModelFilters>) {
  const editing = signal<string | null>(null);
  const settingsTarget = signal<ModelSettingsTarget>();
  const deleteTarget = signal<DeleteTarget>();
  return { ...filters, editing, settingsTarget, deleteTarget };
}

type ModelView = ReturnType<typeof createModelView>;

interface ChannelGroup {
  id: string;
  channel?: ChannelRow;
  models: ModelRow[];
}

function host(channel: ChannelRow) {
  return URL.parse(channel.baseUrl)?.host ?? "—";
}

function filterChannelGroups(channels: ChannelRow[], models: ModelRow[], queryText: string): ChannelGroup[] {
  const byChannel = new Map<string, ChannelGroup>();
  for (const channel of channels) byChannel.set(channel.id, { id: channel.id, channel, models: [] });
  for (const row of models) {
    let group = byChannel.get(row.channelId);
    if (!group && row.channelId === "") {
      group = { id: "unassigned", models: [] };
      byChannel.set("", group);
    }
    group?.models.push(row);
  }
  const query = queryText.trim().toLowerCase();
  return [...byChannel.values()].flatMap(group => {
    const channel = group.channel;
    const groupFields = channel
      ? [channel.name, channel.protocol, protocolLabel(channel.protocol), host(channel)]
      : ["unassigned", t("channels.unassigned")];
    const channelMatched = !query || groupFields.some(value => value.toLowerCase().includes(query));
    const matchedModels = channelMatched ? group.models : group.models.filter(row =>
      [row.name, row.model, row.protocol, protocolLabel(row.protocol)].some(value => value.toLowerCase().includes(query)),
    );
    return matchedModels.length || (channelMatched && channel) ? [{ ...group, models: matchedModels }] : [];
  });
}

export function ModelActions(props: {
  view: ModelView;
  channels: ChannelRow[];
  models: ModelRow[];
  testing: ModelTesting;
  empty: boolean;
}) {
  const { editing, search, collapsed, settingsTarget, deleteTarget } = props.view;
  const busy = () => props.testing.blocked() || editing() !== null || !!settingsTarget() || !!deleteTarget();
  const visibleModels = computed(() => {
    const query = search().trim();
    const hidden = collapsed();
    return filterChannelGroups(props.channels, props.models, search())
      .filter(group => !!query || !hidden.has(group.id))
      .flatMap(group => group.models)
      .filter(model => {
        const channel = props.channels.find(item => item.id === model.channelId);
        return !!model.testVersion && !!model.origin && (!channel || channel.hasEnabledGrant);
      });
  });
  const batchRunning = () => props.testing.batchRunning();
  const batchLabel = () => {
    if (!batchRunning()) return t("models.batchTest");
    if (props.testing.stopping()) return t("settings.stopping");
    const { done, total } = props.testing.progress();
    return t("models.batchTesting", { done: String(done), total: String(total) });
  };
  let input: InputRef;
  return (
    <>
      <If when={!props.empty}>
        <View class="h-8 w-44 flex-row items-center gap-1.5 rounded-lg border border-input bg-card pl-2.5 pr-1.5 focus-within:border-primary">
          <Image src={searchIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
          <Input
            ref={ref => { input = ref; }}
            testID="models-search"
            value={search()}
            placeholder={t("models.searchHint")}
            accessibilityLabel={t("models.search")}
            autoCorrect={false}
            autoCapitalize="none"
            onChange={({ value }) => search.set(value)}
            class="h-7 min-w-0 flex-1 text-[13px] text-foreground placeholder:text-muted-foreground"
          />
          <If when={search().length > 0}>
            <Button testID="models-clear" accessibilityLabel={t("models.clear")} onPress={() => { search.set(""); input.focus(); }}
              class="size-5 cursor-pointer items-center justify-center rounded-full hover:bg-foreground/[0.10] focus-visible:ring-2 focus-visible:ring-primary">
              <Image src={closeIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
            </Button>
          </If>
        </View>
      </If>
      <If when={props.models.length > 0 || batchRunning()}>
        <Button
          testID="models-batch-test"
          accessibilityLabel={batchLabel()}
          disabled={batchRunning() ? props.testing.stopping() : busy() || visibleModels().length === 0}
          onPress={() => batchRunning() ? props.testing.stop() : props.testing.startBatch(visibleModels())}
          class={`h-8 shrink-0 cursor-pointer justify-center rounded-lg border px-3 transition-colors duration-150 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
            batchRunning()
              ? "border-destructive/40 bg-destructive/10 hover:bg-destructive/20"
              : "border-border bg-card hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16]"
          }`}
        >
          <Text class={`text-[13px] font-medium tabular-nums ${batchRunning() ? "text-destructive" : "text-foreground"}`}>
            {batchLabel()}
          </Text>
        </Button>
      </If>
      <Button
        testID="models-add"
        accessibilityLabel={t("channels.create")}
        disabled={busy()}
        onPress={() => editing.set("")}
        class="h-8 shrink-0 cursor-pointer flex-row items-center justify-center gap-1 rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
      >
        <Image src={addIcon} class="size-4" style={{ tintColor: token("primary-foreground") }} />
        <Text class="text-[13px] font-medium text-primary-foreground">{t("channels.create")}</Text>
      </Button>
    </>
  );
}

const rowActionClass = "h-7 shrink-0 cursor-pointer items-center justify-center rounded-[7px] border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const rowStopClass = "h-7 shrink-0 cursor-pointer items-center justify-center rounded-[7px] border border-destructive/40 bg-destructive/10 px-2.5 transition-colors duration-150 hover:bg-destructive/20 active:opacity-80 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const iconActionClass = "size-7 shrink-0 cursor-pointer items-center justify-center rounded-[7px] border border-border bg-card transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const iconDangerClass = "size-7 shrink-0 cursor-pointer items-center justify-center rounded-[7px] border border-border bg-card transition-colors duration-150 hover:border-destructive/40 hover:bg-destructive/10 active:bg-destructive/20 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const switchClass = "shrink-0 rounded-full disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const switchTrackClass = "h-4 w-7 rounded-full bg-muted-foreground p-0.5 checked:bg-action";
const switchThumbClass = "size-3 rounded-full bg-white checked:translate-x-3";

const cols = {
  name: "min-w-0 flex-1",
  host: "w-[20%] min-w-[136px] shrink-0 px-2",
  status: "w-[144px] shrink-0 px-2",
  actions: "w-[290px] shrink-0 px-2",
} as const;

function channelBatchTargets(group: ChannelGroup): ModelRow[] {
  const channel = group.channel;
  return group.models.filter(model =>
    !!model.testVersion && !!model.origin && (!channel || channel.hasEnabledGrant),
  );
}

function formatContextLabel(tokens: number | null | undefined, fallbackPreset: string) {
  if (tokens != null && Number.isFinite(tokens) && tokens > 0) {
    if (tokens >= 999_500) {
      const value = tokens % 1_000_000 === 0 ? String(tokens / 1_000_000) : (tokens / 1_000_000).toFixed(1).replace(/\.0$/, "");
      return `${value}M`;
    }
    if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}K`;
    return String(tokens);
  }
  return (fallbackPreset.trim() || "200k").toUpperCase();
}

function formatTestDuration(durationMs?: number) {
  if (durationMs == null || !Number.isSafeInteger(durationMs) || durationMs < 0) return;
  if (durationMs >= 10_000) return `${(durationMs / 1000).toFixed(1).replace(/\.0$/, "")}s`;
  return `${durationMs}ms`;
}

function TestBadge(props: { id: string; outcome: ModelTestOutcome; onDetails: (receipt: ModelTestReceipt) => void }) {
  const label = () => {
    switch (props.outcome.status) {
      case "queued": return t("models.batchQueued");
      case "testing": return t("models.batchRunning");
      case "ok": return formatTestDuration(props.outcome.durationMs) ?? t("models.batchPassed");
      case "failed": return t("models.batchFailed");
      case "cancelled": return t("models.batchCancelled");
    }
  };
  const tone = () => {
    switch (props.outcome.status) {
      case "ok": return "border-primary/30 bg-accent text-primary";
      case "failed": return "border-destructive/30 bg-destructive/10 text-destructive";
      default: return "border-border bg-muted/60 text-muted-foreground";
    }
  };
  const textTone = () => props.outcome.status === "ok" ? "text-primary"
    : props.outcome.status === "failed" ? "text-destructive" : "text-muted-foreground";
  const detail = () => props.outcome.detail?.trim() || props.outcome.receipt?.detail?.trim() || undefined;
  const issue = () => props.outcome.status === "failed"
    ? (props.outcome.issue ? t(props.outcome.issue) : detail())
    : undefined;
  const receipt = () => props.outcome.receipt;
  return (
    <If when={receipt()} else={
      <View
        testID={`models-test-status-${props.id}`}
        accessibilityDescription={issue()}
        tooltip={issue() ? (
          <Tooltip class="max-w-[280px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
            <Text class="text-xs text-destructive">{issue()}</Text>
          </Tooltip>
        ) : undefined}
        class={`h-6 max-w-[96px] min-w-0 shrink items-center justify-center rounded-full border px-2 ${tone()}`}
      >
        <Text class={`max-w-full truncate text-[11px] font-medium tabular-nums ${textTone()}`}>
          {label()}
        </Text>
      </View>
    }>
      {value => (
        <Button
          testID={`models-test-status-${props.id}`}
          hasPopup
          accessibilityLabel={label()}
          accessibilityDescription={t("modelTest.title")}
          tooltip={issue() ? (
            <Tooltip class="max-w-[280px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
              <Text class="text-xs text-destructive">{issue()}</Text>
            </Tooltip>
          ) : undefined}
          onPress={() => props.onDetails(value())}
          class={`h-6 max-w-[96px] min-w-0 shrink cursor-pointer items-center justify-center rounded-full border px-2 transition-colors duration-150 hover:opacity-80 focus-visible:ring-2 focus-visible:ring-primary ${tone()}`}
        >
          <Text class={`max-w-full truncate text-[11px] font-medium tabular-nums ${textTone()}`}>
            {label()}
          </Text>
        </Button>
      )}
    </If>
  );
}

function ChannelTable(props: {
  groups: ChannelGroup[];
  query: string;
  collapsed: Set<string>;
  defaultContextWindow: string;
  editDisabled: boolean;
  dialogLocked: boolean;
  testing: ModelTesting;
  edit: (id: string) => void;
  toggle: (id: string) => void;
  switching: (id: string) => boolean;
  togglingChannel: (id: string) => boolean;
  togglingModel: (id: string) => boolean;
  setChannelEnabled: (id: string, revision: string, enabled: boolean) => void;
  setModelEnabled: (id: string, revision: string | undefined, enabled: boolean) => void;
  setDefault: (id: string) => void;
  onTestDetails: (receipt: ModelTestReceipt) => void;
  editSettings: (target: ModelSettingsTarget) => void;
  requestDelete: (target: DeleteTarget) => void;
}) {
  const expanded = (group: ChannelGroup) => !!props.query || !props.collapsed.has(group.id);
  return (
    <View selectable>
      <Table testID="channels-table" accessibilityLabel={t("channels.table")} class="w-full gap-2.5">
        <TableHeader style={{ userSelect: "none" }} class="overflow-hidden rounded-[10px] border border-border/75 bg-muted/45">
          <TableRow testID="channels-header" class="h-[32px] items-center">
            <TableHead class={`${cols.name} px-3`}>
              <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.nameOrModel")}</Text>
            </TableHead>
            <TableHead class={cols.host}>
              <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.hostOrModelId")}</Text>
            </TableHead>
            <TableHead class={cols.status}>
              <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.protocolOrDefault")}</Text>
            </TableHead>
            <TableHead class={cols.actions}>
              <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.operations")}</Text>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody class="gap-3">
          <Each of={props.groups} key={group => group.id}>
            {group => {
              const channel = () => group().channel;
              const name = () => channel()?.name ?? t("channels.unassigned");
              const channelEnabled = () => isChannelEnabled(channel());
              const isExpanded = () => expanded(group());
              const serviceHost = () => channel() ? host(channel()!) : "—";
              const brand = () => channel()?.protocol === "anthropic" ? claudeIcon
                : channel() && channel()!.protocol !== "gemini" ? openAiIcon : providerIcon;
              const multiKeys = () => {
                const keys = channel()?.keys;
                return keys && keys.length > 1 ? keys : undefined;
              };
              const batchTargets = () => channelBatchTargets(group());
              const isChannelBatchRunning = () => props.testing.batchRunning() && props.testing.batchChannelId() === group().id;
              const noKey = () => channel()?.hasEnabledGrant === false;
              const channelBatchLabel = () => {
                if (!isChannelBatchRunning()) return t("channels.batchTest");
                if (props.testing.stopping()) return t("settings.stopping");
                const { done, total } = props.testing.progress();
                return t("channels.batchStopping", { done: String(done), total: String(total) });
              };
              return (
                <TableBody
                  testID={`channels-group-${group().id}`}
                  class="overflow-hidden rounded-[14px] border border-border bg-card"
                >
                  <TableRow
                    testID={`channels-row-${group().id}`}
                    class={`h-[48px] items-center bg-muted/85 hover:bg-muted ${isExpanded() ? "border-b border-border" : ""}`}
                  >
                    <TableCell class={`${cols.name} flex-row items-center gap-2 pl-2.5 pr-3`}>
                      <View class={`h-5 w-[3px] shrink-0 rounded-full ${channelEnabled() ? "bg-primary" : "bg-muted-foreground/35"}`} />
                      <Button
                        testID={`channels-toggle-${group().id}`}
                        accessibilityLabel={t("channels.toggleNamed", { name: name() })}
                        expanded={isExpanded()}
                        disabled={!!props.query}
                        onPress={() => props.toggle(group().id)}
                        style={{ userSelect: "none" }}
                        class="size-6 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-70 focus-visible:ring-2 focus-visible:ring-primary"
                      >
                        <Image src={isExpanded() ? downIcon : rightIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
                      </Button>
                      <View class={`size-7 shrink-0 items-center justify-center rounded-md border border-border bg-card ${channelEnabled() ? "" : "opacity-55"}`}>
                        <Image src={brand()} class={channel()?.protocol === "anthropic" ? "size-4" : "size-[15px]"}
                          style={channel()?.protocol === "anthropic" ? undefined : { tintColor: token("foreground") }} />
                      </View>
                      <Text class={`min-w-0 shrink truncate text-sm font-semibold ${channelEnabled() ? "text-foreground" : "text-muted-foreground"}`} tooltip={
                        <Tooltip class="max-w-[360px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                          <Text class="text-[13px] font-medium text-foreground">{name()}</Text>
                          <Text class="text-xs text-muted-foreground">{serviceHost()}</Text>
                        </Tooltip>
                      }>{name()}</Text>
                      <Text class="shrink-0 rounded-full border border-border bg-card px-1.5 py-0.5 text-[11px] font-medium tabular-nums text-muted-foreground">
                        {group().models.length}
                      </Text>
                      <If when={multiKeys()}>
                        {keys => {
                          const total = () => keys().length;
                          const enabled = () => keys().filter(key => key.enabled).length;
                          const label = () => enabled() === total()
                            ? t("channels.keysBadge", { count: String(total()) })
                            : t("channels.keysBadgePartial", { enabled: String(enabled()), total: String(total()) });
                          return (
                            <Text
                              testID={`channels-keys-${group().id}`}
                              tooltip={
                                <Tooltip class="max-w-[260px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                                  <Text class="text-xs text-foreground">
                                    {enabled() > 0
                                      ? t("channels.keysBadgeHint", { enabled: String(enabled()) })
                                      : t("channels.noKey")}
                                  </Text>
                                </Tooltip>
                              }
                              class={`shrink-0 rounded-full border px-1.5 py-0.5 text-[11px] font-medium tabular-nums ${
                                enabled() > 0
                                  ? "border-primary/25 bg-accent text-primary"
                                  : "border-destructive/30 bg-destructive/10 text-destructive"
                              }`}
                            >
                              {label()}
                            </Text>
                          );
                        }}
                      </If>
                    </TableCell>
                    <TableCell class={`${cols.host} min-w-0`}>
                      <Text class={`truncate font-mono text-xs text-muted-foreground ${channelEnabled() ? "" : "opacity-70"}`}>{serviceHost()}</Text>
                    </TableCell>
                    <TableCell class={`${cols.status} min-w-0 flex-row items-center gap-1.5`}>
                      <If when={channel()}>
                        {value => (
                          <>
                            <Text class="min-w-0 shrink truncate rounded-md border border-border bg-card px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground">
                              {protocolLabel(value().protocol)}
                            </Text>
                            <If when={!channelEnabled()}>
                              <Text testID={`channels-muted-${group().id}`} class="shrink-0 rounded-md border border-border bg-background/80 px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground">
                                {t("channels.muted")}
                              </Text>
                            </If>
                          </>
                        )}
                      </If>
                    </TableCell>
                    <TableCell style={{ userSelect: "none" }} class={`${cols.actions} flex-row items-center gap-1.5`}>
                      <If when={channel()}>
                        {value => (
                          <>
                            <Switch
                              testID={`channels-enable-${group().id}`}
                              checked={channelEnabled()}
                              disabled={props.editDisabled || props.togglingChannel(value().id) || !!value().readOnly}
                              accessibilityLabel={t(channelEnabled() ? "channels.disableNamed" : "channels.enableNamed", { name: name() })}
                              tooltip={
                                <Tooltip class="max-w-[260px] rounded-md border border-border bg-card px-2.5 py-1.5 shadow-sm">
                                  <Text class="text-xs text-foreground">
                                    {t(channelEnabled() ? "channels.disableHint" : "channels.enableHint")}
                                  </Text>
                                </Tooltip>
                              }
                              onChange={({ checked }) => props.setChannelEnabled(value().id, value().revision, checked)}
                              hitSlop={4}
                              class={switchClass}
                              trackClass={switchTrackClass}
                              thumbClass={switchThumbClass}
                            />
                            <Button
                              testID={`channels-edit-${group().id}`}
                              accessibilityLabel={t("channels.editNamed", { name: name() })}
                              disabled={props.editDisabled || !!value().readOnly}
                              onPress={() => props.edit(value().id)}
                              class="h-7 shrink-0 cursor-pointer flex-row items-center justify-center gap-1 rounded-[7px] border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                            >
                              <Image src={editIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
                              <Text class="text-xs font-medium text-foreground">{t("channels.editAction")}</Text>
                            </Button>
                            <Button
                              testID={`channels-delete-${group().id}`}
                              accessibilityLabel={t("channels.deleteNamed", { name: name() })}
                              tooltip={<Tooltip class="rounded-md bg-foreground px-2 py-1"><Text class="text-xs text-background">{t("channels.deleteAction")}</Text></Tooltip>}
                              disabled={props.editDisabled || !!value().readOnly}
                              onPress={() => props.requestDelete({ kind: "channel", id: value().id, revision: value().revision, name: value().name })}
                              class={iconDangerClass}
                            >
                              <Image src={trashIcon} class="size-3.5" style={{ tintColor: token("destructive") }} />
                            </Button>
                            <Button
                              testID={`channels-batch-test-${group().id}`}
                              accessibilityLabel={isChannelBatchRunning() ? channelBatchLabel() : t("channels.batchTestNamed", { name: name() })}
                              accessibilityDescription={noKey() ? t("channels.noKey") : undefined}
                              tooltip={noKey() ? (
                                <Tooltip class="max-w-[280px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                                  <Text class="text-xs text-destructive">{t("channels.noKey")}</Text>
                                </Tooltip>
                              ) : undefined}
                              disabled={isChannelBatchRunning()
                                ? props.testing.stopping()
                                : props.editDisabled || batchTargets().length === 0}
                              onPress={() => isChannelBatchRunning()
                                ? props.testing.stop()
                                : props.testing.startBatch(batchTargets(), group().id)}
                              class={isChannelBatchRunning() ? rowStopClass : rowActionClass}
                            >
                              <Text class={`text-xs font-medium tabular-nums ${isChannelBatchRunning() ? "text-destructive" : "text-foreground"}`}>
                                {channelBatchLabel()}
                              </Text>
                            </Button>
                          </>
                        )}
                      </If>
                    </TableCell>
                  </TableRow>
                  <If when={isExpanded()}>
                    <TableBody testID={`models-table-${group().id}`} accessibilityLabel={t("models.table", { name: name() })}>
                      <If when={group().models.length > 0} else={
                        <TableRow class="h-[40px] items-center">
                          <TableCell testID={`channels-empty-${group().id}`} class="pl-11 pr-3">
                            <Text class="text-xs text-muted-foreground">{t("channels.noEnabledModels")}</Text>
                          </TableCell>
                        </TableRow>
                      }>
                        <Each of={group().models} key={row => row.id}>
                          {(row, index) => {
                            const outcome = () => {
                              const current = props.testing.results().get(row().id);
                              return current?.testVersion === row().testVersion ? current : undefined;
                            };
                            return (
                              <ModelLine row={row()} channel={channel()} defaultContextWindow={props.defaultContextWindow}
                                isFirst={index() === 0} isLast={index() === group().models.length - 1}
                                testing={props.testing} outcome={outcome()}
                                editSettings={props.editSettings} onTestDetails={props.onTestDetails}
                                requestDelete={() => props.requestDelete({ kind: "model", id: row().id, revision: channel()?.revision, name: row().name })}
                                disabled={props.editDisabled} dialogLocked={props.dialogLocked} switching={props.switching(row().id)}
                                toggling={props.togglingModel(row().id)}
                                setEnabled={enabled => props.setModelEnabled(row().id, channel()?.revision, enabled)}
                                setDefault={() => props.setDefault(row().id)} test={() => props.testing.startSingle(row())} />
                            );
                          }}
                        </Each>
                      </If>
                    </TableBody>
                  </If>
                </TableBody>
              );
            }}
          </Each>
        </TableBody>
      </Table>
    </View>
  );
}

function ModelLine(props: {
  row: ModelRow;
  channel?: ChannelRow;
  defaultContextWindow: string;
  isFirst: boolean;
  isLast: boolean;
  testing: ModelTesting;
  outcome?: ModelTestOutcome;
  disabled: boolean;
  dialogLocked: boolean;
  switching: boolean;
  toggling: boolean;
  setEnabled: (enabled: boolean) => void;
  setDefault: () => void;
  test: () => void;
  onTestDetails: (receipt: ModelTestReceipt) => void;
  editSettings: (target: ModelSettingsTarget) => void;
  requestDelete: () => void;
}) {
  const showId = () => props.row.model !== props.row.name;
  const modelName = () => [props.channel?.name, props.row.name, ...(showId() ? [props.row.model] : [])].join(" · ");
  const channelEnabled = () => isChannelEnabled(props.channel);
  const modelEnabled = () => isModelEnabled(props.row);
  const modelActive = () => channelEnabled() && modelEnabled();
  const hasExplicitContext = () => props.row.contextWindowTokens != null && Number.isFinite(props.row.contextWindowTokens) && props.row.contextWindowTokens > 0;
  const contextLabel = () => formatContextLabel(props.row.contextWindowTokens, props.defaultContextWindow);
  const isRowRunning = () => props.testing.isRunning(props.row.id);
  const isRowStopping = () => props.testing.isStopping(props.row.id);
  const noKey = () => props.channel?.hasEnabledGrant === false;
  const testDisabled = () => props.dialogLocked || !props.testing.canTest(props.row.id) || !props.row.testVersion || !props.row.origin || noKey();
  const showOverrideIcon = () => !props.channel || props.row.protocol !== props.channel.protocol;
  return (
    <TableRow testID={`models-row-${props.row.id}`} class={`h-[40px] items-center ${props.isFirst ? "" : "border-t border-border/55"} ${
      modelActive() && props.row.isDefault ? "bg-accent/30 hover:bg-accent/45" : "hover:bg-foreground/[0.035]"
    }`}>
      <TableCell class={`${cols.name} h-full flex-row items-center gap-2 pl-8 pr-3`}>
        <View class="h-full w-3.5 shrink-0 flex-row items-center">
          <View class={`w-px bg-border ${props.isLast ? "h-1/2 self-start" : "h-full"}`} />
          <View class="h-px flex-1 bg-border" />
        </View>
        <If when={showOverrideIcon()} else={
          <View class={`size-1.5 shrink-0 rounded-full ${
            modelActive()
              ? (props.row.isDefault ? "bg-primary" : "bg-muted-foreground/50")
              : "bg-muted-foreground/25"
          }`} />
        }>
          <If when={props.row.protocol === "anthropic"} else={
            <Image src={props.row.protocol === "gemini" ? providerIcon : openAiIcon}
              class={`size-3.5 shrink-0 ${modelActive() ? "" : "opacity-50"}`} style={{ tintColor: token("foreground") }} />
          }>
            <Image src={claudeIcon} class={`size-3.5 shrink-0 ${modelActive() ? "" : "opacity-50"}`} />
          </If>
        </If>
        <Text
          class={`min-w-0 shrink truncate text-[13px] ${
            modelActive()
              ? (props.row.isDefault ? "font-medium text-foreground" : "font-normal text-foreground/90")
              : "font-normal text-muted-foreground"
          }`}
          tooltip={
            <Tooltip class="max-w-[360px] gap-1 rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
              <Text class="text-[13px] font-medium text-foreground">{props.row.name}</Text>
              <If when={showId()}><Text class="font-mono text-xs text-muted-foreground">{props.row.model}</Text></If>
              <If when={props.row.protocol === "gemini"}><Text class="text-xs text-muted-foreground">{t("models.geminiLimit")}</Text></If>
            </Tooltip>
          }
        >{props.row.name}</Text>
        <Text
          testID={`models-context-${props.row.id}`}
          accessibilityLabel={t(hasExplicitContext() ? "models.contextBadge" : "models.contextDefaultBadge", { value: contextLabel() })}
          class={`shrink-0 rounded border px-1.5 py-0.5 font-mono text-[10px] tabular-nums ${
            modelActive() ? "" : "opacity-60"
          } ${
            hasExplicitContext()
              ? "border-foreground/[0.14] bg-muted/70 font-medium text-foreground/85"
              : "border-border bg-transparent text-muted-foreground"
          }`}
        >{contextLabel()}</Text>
      </TableCell>
      <TableCell class={`${cols.host} min-w-0`}>
        <Text class={`truncate font-mono text-xs text-muted-foreground ${modelActive() ? "" : "opacity-70"}`}>{props.row.model}</Text>
      </TableCell>
      <TableCell style={{ userSelect: "none" }} class={`${cols.status} flex-row items-center`}>
        <If when={modelActive()} else={
          <Text testID={`models-muted-${props.row.id}`} class="truncate text-xs text-muted-foreground">
            {t(channelEnabled() ? "models.muted" : "models.channelMuted")}
          </Text>
        }>
          <If when={props.row.isDefault} else={
            <Button
              testID={`models-set-default-${props.row.id}`}
              disabled={props.disabled}
              onPress={props.setDefault}
              class="h-7 cursor-pointer items-center justify-center rounded-[7px] px-2 transition-colors duration-150 hover:bg-accent active:opacity-80 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="truncate text-xs font-medium text-primary">{props.switching ? t("models.saving") : t("models.setDefault")}</Text>
            </Button>
          }>
            <View testID={`models-default-${props.row.id}`} class="flex-row items-center gap-1">
              <Image src={checkIcon} class="size-3.5 shrink-0" style={{ tintColor: token("primary") }} />
              <Text class="min-w-0 shrink truncate text-xs font-semibold text-primary">{t("models.defaultModel")}</Text>
            </View>
          </If>
        </If>
      </TableCell>
      <TableCell style={{ userSelect: "none" }} class={`${cols.actions} flex-row items-center gap-1.5`}>
        <If when={props.channel} else={<View class="w-7 shrink-0" />}>
          <Switch
            testID={`models-enable-${props.row.id}`}
            checked={modelEnabled()}
            disabled={props.disabled || props.toggling || !!props.channel?.readOnly}
            accessibilityLabel={t(modelEnabled() ? "models.disableNamed" : "models.enableNamed", { name: props.row.name })}
            tooltip={
              <Tooltip class="max-w-[260px] rounded-md border border-border bg-card px-2.5 py-1.5 shadow-sm">
                <Text class="text-xs text-foreground">
                  {t(!channelEnabled() ? "models.channelMutedHint" : modelEnabled() ? "models.disableHint" : "models.enableHint")}
                </Text>
              </Tooltip>
            }
            onChange={({ checked }) => props.setEnabled(checked)}
            hitSlop={4}
            class={switchClass}
            trackClass={switchTrackClass}
            thumbClass={switchThumbClass}
          />
        </If>
        <If when={props.channel} else={<View class="size-7 shrink-0" />}>
          <Button
            testID={`models-settings-${props.row.id}`}
            accessibilityLabel={t("models.settingsNamed", { name: modelName() })}
            tooltip={<Tooltip class="rounded-md bg-foreground px-2 py-1"><Text class="text-xs text-background">{t("models.settingsAction")}</Text></Tooltip>}
            disabled={props.disabled || !props.row.testVersion || !!props.channel?.readOnly}
            onPress={() => props.editSettings({ id: props.row.id, name: modelName(), model: props.row.model, version: props.row.testVersion })}
            class={iconActionClass}
          >
            <Image src={settingsIcon} class="size-3.5" style={{ tintColor: token("foreground") }} />
          </Button>
        </If>
        <Button
          testID={`models-delete-${props.row.id}`}
          accessibilityLabel={t("models.deleteNamed", { name: props.row.name })}
          tooltip={<Tooltip class="rounded-md bg-foreground px-2 py-1"><Text class="text-xs text-background">{t("models.deleteAction")}</Text></Tooltip>}
          disabled={props.disabled || !!props.channel?.readOnly}
          onPress={props.requestDelete}
          class={iconDangerClass}
        >
          <Image src={trashIcon} class="size-3.5" style={{ tintColor: token("destructive") }} />
        </Button>
        <If when={isRowRunning()} else={
          <Button
            testID={`models-test-${props.row.id}`}
            accessibilityLabel={t("models.test", { name: props.row.name })}
            accessibilityDescription={noKey() ? t("channels.noKey") : undefined}
            tooltip={noKey() ? (
              <Tooltip class="max-w-[280px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                <Text class="text-xs text-destructive">{t("channels.noKey")}</Text>
              </Tooltip>
            ) : undefined}
            disabled={testDisabled()}
            onPress={props.test}
            class={rowActionClass}
          >
            <Text class="text-xs font-medium text-foreground">{t("settings.test")}</Text>
          </Button>
        }>
          <Button
            testID={`models-stop-${props.row.id}`}
            accessibilityLabel={t("settings.stop")}
            disabled={isRowStopping()}
            onPress={() => props.testing.stopOne(props.row.id)}
            class={rowStopClass}
          >
            <Text class="text-xs font-medium text-destructive">
              {isRowStopping() ? t("settings.stopping") : t("settings.stop")}
            </Text>
          </Button>
        </If>
        <If when={props.outcome}>
          {outcome => <TestBadge id={props.row.id} outcome={outcome()} onDetails={props.onTestDetails} />}
        </If>
      </TableCell>
    </TableRow>
  );
}

function DeleteConfirmDialog(props: {
  target: DeleteTarget;
  deleting: boolean;
  confirm: () => void;
  close: () => void;
}) {
  const title = () => props.target.kind === "channel" ? t("channels.deleteTitle") : t("models.deleteTitle");
  const body = () => props.target.kind === "channel"
    ? t("channels.deleteConfirm", { name: props.target.name })
    : t("models.deleteConfirm", { name: props.target.name });
  const action = () => props.deleting
    ? t("models.deleting")
    : props.target.kind === "channel" ? t("channels.deleteAction") : t("models.deleteAction");
  return (
    <Dialog
      testID="models-delete-dialog"
      accessibilityLabel={title()}
      animation="fade"
      backdropTestID="models-delete-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!props.deleting}
      closeOnEscape={!props.deleting}
      closeOnSwipe={false}
      onOpenChange={() => { if (!props.deleting) props.close(); }}
      class="m-auto w-[90%] max-w-[420px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{title()}</Text>
        <Button
          testID="models-delete-close"
          accessibilityLabel={t("channels.close")}
          disabled={props.deleting}
          onPress={props.close}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <View selectable class="px-[18px] py-4">
        <Text testID="models-delete-message" class="text-[13px] leading-relaxed text-muted-foreground">{body()}</Text>
      </View>
      <View style={{ userSelect: "none" }} class="flex-row items-center justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button
          testID="models-delete-cancel"
          disabled={props.deleting}
          onPress={props.close}
          class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button
          testID="models-delete-confirm"
          disabled={props.deleting}
          onPress={props.confirm}
          class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-destructive px-3 transition-colors duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-destructive"
        >
          <Text class="text-[13px] font-medium text-white">{action()}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}

export function Models(props: {
  channels: ChannelRow[];
  models: ModelRow[];
  defaultContextWindow: string;
  onTestDetails: (receipt: ModelTestReceipt) => void;
  view: ModelView;
  testing: ModelTesting;
  pricing: PricingActions;
  limits: LimitsActions;
  channelApiKeys: DesktopGateway["channelApiKeys"];
  discoverChannel: DesktopGateway["discoverChannel"];
  saveChannel: SaveChannel;
  deleteChannel: (id: string, revision: string) => Promise<boolean>;
  deleteModel: (id: string, revision?: string) => Promise<boolean>;
  setChannelEnabled: (id: string, revision: string, enabled: boolean) => Promise<boolean>;
  setModelEnabled: (id: string, revision: string | undefined, enabled: boolean) => Promise<boolean>;
  setDefault: (id: string) => Promise<boolean>;
}) {
  const { editing, search, collapsed, settingsTarget, deleteTarget } = props.view;
  const switching = signal<string | null>(null);
  const togglingChannel = signal<string | null>(null);
  const togglingModel = signal<string | null>(null);
  const deleting = signal(false);
  const activeChannel = computed(() => editing() === null ? undefined : props.channels.find(item => item.id === editing()) ?? undefined);
  const groups = computed(() => filterChannelGroups(props.channels, props.models, ""));
  const filteredGroups = computed(() => filterChannelGroups(props.channels, props.models, search()));
  const dialogLocked = () => editing() !== null || switching() !== null || togglingChannel() !== null || togglingModel() !== null || !!settingsTarget() || !!deleteTarget() || deleting();
  const locked = () => props.testing.blocked() || dialogLocked();
  let active = true;

  cleanup(() => {
    active = false;
    editing.set(null);
    settingsTarget.set(undefined);
    deleteTarget.set(undefined);
  });

  function toggleChannel(id: string) {
    if (search().trim()) return;
    collapsed.update(previous => {
      const next = new Set(previous);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  async function setDefault(id: string) {
    if (locked()) return;
    switching.set(id);
    try {
      await props.setDefault(id);
    } finally {
      switching.set(null);
    }
  }

  async function toggleChannelEnabled(id: string, revision: string, enabled: boolean) {
    if (locked()) return;
    togglingChannel.set(id);
    try {
      await props.setChannelEnabled(id, revision, enabled);
    } finally {
      if (active) togglingChannel.set(null);
    }
  }

  async function toggleModelEnabled(id: string, revision: string | undefined, enabled: boolean) {
    if (locked()) return;
    togglingModel.set(id);
    try {
      await props.setModelEnabled(id, revision, enabled);
    } finally {
      if (active) togglingModel.set(null);
    }
  }

  async function confirmDelete() {
    const target = deleteTarget();
    if (!target || deleting() || props.testing.blocked()) return;
    deleting.set(true);
    try {
      const deleted = target.kind === "channel"
        ? await props.deleteChannel(target.id, target.revision)
        : await props.deleteModel(target.id, target.revision);
      if (active && deleted) {
        if (target.kind === "channel") {
          collapsed.update(previous => {
            if (!previous.has(target.id)) return previous;
            const next = new Set(previous);
            next.delete(target.id);
            return next;
          });
        }
        deleteTarget.set(undefined);
      }
    } finally {
      if (active) deleting.set(false);
    }
  }

  return (
    <>
      <View class="min-h-0 flex-1 gap-2.5">
        <If when={props.testing.firstUse() && !search().trim() && groups().length > 0}>
          <View selectable class="shrink-0">
            <Text role="text" testID="setup-choose" accessibilityLiveRegion="polite" class="text-[13px] text-muted-foreground">
              {(() => {
                const step = modelSetup(props).step;
                return step === "key" ? t("setup.keyHint") : step === "enable" ? t("setup.enableHint") : t("setup.choose");
              })()}
            </Text>
          </View>
        </If>
        <Scroll class="min-h-0 flex-1" contentClass="pb-4">
          <If when={filteredGroups().length > 0} else={
            <View selectable class="items-center gap-2 rounded-[14px] border border-border bg-card px-5 py-9">
              <If when={props.models.length > 0 || props.channels.length > 0} else={
                <Text testID="models-empty" class="text-sm text-muted-foreground">{t("models.empty")}</Text>
              }>
                <If when={search().trim().length > 0} else={
                  <Text testID="models-empty" class="text-sm text-muted-foreground">{t("models.empty")}</Text>
                }>
                  <Text testID="models-no-results" class="text-sm text-muted-foreground">{t("models.noResults")}</Text>
                  <Button testID="models-reset" style={{ userSelect: "none" }} onPress={() => search.set("")} class="h-7 cursor-pointer justify-center rounded-lg px-3 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                    <Text class="text-[13px] font-medium text-primary">{t("models.reset")}</Text>
                  </Button>
                </If>
              </If>
            </View>
          }>
            <ChannelTable groups={filteredGroups()} query={search().trim()} collapsed={collapsed()}
              defaultContextWindow={props.defaultContextWindow} editDisabled={locked()} dialogLocked={dialogLocked()}
              testing={props.testing}
              edit={editing.set} toggle={toggleChannel} switching={id => switching() === id}
              togglingChannel={id => togglingChannel() === id} togglingModel={id => togglingModel() === id}
              setChannelEnabled={(id, revision, enabled) => void toggleChannelEnabled(id, revision, enabled)}
              setModelEnabled={(id, revision, enabled) => void toggleModelEnabled(id, revision, enabled)}
              setDefault={id => void setDefault(id)} onTestDetails={props.onTestDetails}
              editSettings={settingsTarget.set} requestDelete={deleteTarget.set} />
          </If>
        </Scroll>
      </View>
      <If when={settingsTarget()}>
        {target => <ModelSettingsForm target={target()} limits={props.limits} pricing={props.pricing} close={() => settingsTarget.set(undefined)}
          blocked={props.testing.blocked()}
          stale={!props.models.some(row => row.id === target().id && row.testVersion === target().version)} />}
      </If>
      <If when={deleteTarget()}>
        {target => (
          <DeleteConfirmDialog
            target={target()}
            deleting={deleting()}
            confirm={() => void confirmDelete()}
            close={() => deleteTarget.set(undefined)}
          />
        )}
      </If>
      <If when={editing() !== null}>
        <ChannelForm channel={activeChannel()} loadApiKeys={props.channelApiKeys} discover={props.discoverChannel} save={props.saveChannel} close={saved => {
          if (saved) {
            search.set("");
            if (editing()) collapsed.update(previous => {
              const next = new Set(previous);
              next.delete(editing()!);
              return next;
            });
          }
          editing.set(null);
        }} />
      </If>
    </>
  );
}
