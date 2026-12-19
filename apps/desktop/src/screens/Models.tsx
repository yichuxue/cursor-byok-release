import type { ChannelRow, Gateway, ModelRow, ModelTestReceipt } from "cursor-byok/native";
import { cleanup, computed, Image, Scroll, signal, Text, token, View, type InputRef } from "nsh";
import { Button, Input, Table, TableBody, TableCell, TableHead, TableHeader, TableRow, Tooltip } from "nsh/base";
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
import rightIcon from "../../assets/mdi/chevron-right.svg";
import { modelSetup } from "./ChannelAccess";
import { ChannelForm, type SaveChannel } from "./ChannelForm";
import { ModelBatch, type SaveModelBatch } from "./ModelBatch";
import { ModelLimitsForm, type LimitsActions, type LimitsTarget } from "./ModelLimitsForm";
import { ModelOrder } from "./ModelOrder";
import { ModelPricingForm, type PricingActions, type PricingTarget } from "./ModelPricingForm";
import { protocolLabel } from "./ModelProtocol";
import { DetachedTest, modelConfirmation, ModelTest, type ModelTesting, testedModel } from "./ModelTest";

export function createModelFilters() {
  const search = signal("");
  const collapsed = signal(new Set<string>());
  function reset() {
    search.set("");
    collapsed.set(new Set());
  }
  return { search, collapsed, reset };
}

export function createModelView(filters: ReturnType<typeof createModelFilters>) {
  const editing = signal<string | null>(null);
  const ordering = signal(false);
  const batching = signal(false);
  const confirming = signal<ModelRow | null>(null);
  const limitsTarget = signal<LimitsTarget>();
  return { ...filters, editing, ordering, batching, confirming, limitsTarget };
}

type ModelView = ReturnType<typeof createModelView>;

export function ModelActions(props: { view: ModelView; disabled: boolean; empty: boolean; noDefault: boolean; canReorder: boolean; canBatch: boolean }) {
  const { editing, ordering, batching, confirming, search } = props.view;
  const busy = () => props.disabled || confirming() !== null || editing() !== null || ordering() || batching() || !!props.view.limitsTarget();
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
              class="size-5 items-center justify-center rounded-full hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
              <Image src={closeIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
            </Button>
          </If>
        </View>
      </If>
      <If when={props.noDefault}>
        <Text testID="models-no-default" class="shrink-0 text-xs text-muted-foreground">{t("models.noDefault")}</Text>
      </If>
      <If when={props.canBatch}>
        <Button testID="models-batch" accessibilityLabel={t("modelBatch.title")} disabled={busy()} onPress={() => batching.set(true)}
          class="h-8 shrink-0 justify-center rounded-lg border border-border bg-card px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("modelBatch.action")}</Text>
        </Button>
      </If>
      <If when={!props.empty}>
        <Button testID="models-reorder" accessibilityLabel={t("modelOrder.title")}
          disabled={!props.canReorder || busy()}
          onPress={() => ordering.set(true)}
          class="h-8 shrink-0 justify-center rounded-lg border border-border bg-card px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("modelOrder.action")}</Text>
        </Button>
      </If>
      <Button
        testID="models-add"
        accessibilityLabel={t("channels.create")}
        disabled={busy()}
        onPress={() => editing.set("")}
        class="h-8 shrink-0 flex-row items-center justify-center gap-1 rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
      >
        <Image src={addIcon} class="size-4" style={{ tintColor: token("primary-foreground") }} />
        <Text class="text-[13px] font-medium text-primary-foreground">{t("channels.create")}</Text>
      </Button>
    </>
  );
}

interface ChannelGroup {
  id: string;
  channel?: ChannelRow;
  models: ModelRow[];
}

function host(channel: ChannelRow) {
  return URL.parse(channel.baseUrl)?.host ?? "—";
}

function ChannelTable(props: {
  groups: ChannelGroup[];
  query: string;
  collapsed: Set<string>;
  editDisabled: boolean;
  edit: (id: string) => void;
  toggle: (id: string) => void;
  switching: (id: string) => boolean;
  setDefault: (id: string) => void;
  clearDefault: () => void;
  test: (model: ModelRow) => void;
  onHistory: (id: string) => void;
  price: (target: PricingTarget) => void;
  editLimits: (target: LimitsTarget) => void;
}) {
  const expanded = (group: ChannelGroup) => !!props.query || !props.collapsed.has(group.id);
  return (
    <Table testID="channels-table" accessibilityLabel={t("channels.table")} class="w-full">
      <TableHeader>
        <TableRow testID="channels-header" class="h-[34px] items-center border-b border-border bg-muted">
          <TableHead class="min-w-0 flex-1 px-3">
            <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.title")}</Text>
          </TableHead>
          <TableHead class="w-[22%] shrink-0 px-2">
            <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.serviceHost")}</Text>
          </TableHead>
          <TableHead class="w-[19%] shrink-0 px-2">
            <Text class="truncate text-xs font-medium text-muted-foreground">{t("models.protocol")}</Text>
          </TableHead>
          <TableHead class="w-[13%] shrink-0 px-2">
            <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.modelCountHeader")}</Text>
          </TableHead>
          <TableHead class="w-[64px] shrink-0 px-2">
            <Text class="truncate text-xs font-medium text-muted-foreground">{t("channels.operations")}</Text>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        <Each of={props.groups} key={group => group.id}>
          {group => {
            const channel = () => group().channel;
            const name = () => channel()?.name ?? t("channels.unassigned");
            const isExpanded = () => expanded(group());
            const serviceHost = () => channel() ? host(channel()!) : "—";
            const brand = () => channel()?.protocol === "anthropic" ? claudeIcon
              : channel() && channel()!.protocol !== "gemini" ? openAiIcon : providerIcon;
            return (
              <TableBody testID={`channels-group-${group().id}`}>
                <TableRow testID={`channels-row-${group().id}`} class="h-[46px] items-center border-b border-border hover:bg-muted/50">
                  <TableCell class="min-w-0 flex-1 flex-row items-center gap-2 px-3">
                    <Button
                      testID={`channels-toggle-${group().id}`}
                      accessibilityLabel={t("channels.toggleNamed", { name: name() })}
                      expanded={isExpanded()}
                      disabled={!!props.query}
                      onPress={() => props.toggle(group().id)}
                      class="size-6 shrink-0 items-center justify-center rounded-md hover:bg-muted disabled:opacity-70 focus-visible:ring-2 focus-visible:ring-primary"
                    >
                      <Image src={isExpanded() ? downIcon : rightIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
                    </Button>
                    <View class="size-7 shrink-0 items-center justify-center rounded-md border border-border bg-background">
                      <Image src={brand()} class={channel()?.protocol === "anthropic" ? "size-4" : "size-[15px]"}
                        style={channel()?.protocol === "anthropic" ? undefined : { tintColor: token("foreground") }} />
                    </View>
                    <Text class="min-w-0 flex-1 truncate text-[13px] font-semibold text-foreground" tooltip={
                      <Tooltip class="max-w-[360px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                        <Text class="text-[13px] font-medium text-foreground">{name()}</Text>
                        <Text class="text-xs text-muted-foreground">{serviceHost()}</Text>
                      </Tooltip>
                    }>{name()}</Text>
                  </TableCell>
                  <TableCell class="w-[22%] min-w-0 shrink-0 px-2">
                    <Text class="truncate font-mono text-xs text-muted-foreground">{serviceHost()}</Text>
                  </TableCell>
                  <TableCell class="w-[19%] min-w-0 shrink-0 items-start px-2">
                    <If when={channel()}>
                      {value => <Text class="max-w-full truncate rounded-md border border-border bg-card px-1.5 py-0.5 text-[11px] text-muted-foreground">{protocolLabel(value().protocol)}</Text>}
                    </If>
                  </TableCell>
                  <TableCell class="w-[13%] shrink-0 px-2">
                    <Text class="text-xs tabular-nums text-muted-foreground">{group().models.length}</Text>
                  </TableCell>
                  <TableCell class="w-[64px] shrink-0 flex-row items-center gap-1 px-2">
                    <If when={channel()}>
                      {value => (
                        <Button
                          testID={`channels-edit-${group().id}`}
                          accessibilityLabel={t("channels.editNamed", { name: name() })}
                          disabled={props.editDisabled}
                          onPress={() => props.edit(value().id)}
                          class="size-7 items-center justify-center rounded-md hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                        >
                          <Image src={editIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
                        </Button>
                      )}
                    </If>
                  </TableCell>
                </TableRow>
                <If when={isExpanded()}>
                  <TableRow class="border-b border-border bg-background/30">
                    <TableCell class="w-full px-2 pb-2 pl-9 pt-1.5">
                      <View class="overflow-hidden rounded-lg border border-border bg-card">
                        <Table testID={`models-table-${group().id}`} accessibilityLabel={t("models.table", { name: name() })} class="w-full">
                          <TableHeader>
                            <TableRow testID={`models-header-${group().id}`} class="h-[31px] items-center border-b border-border bg-muted/70">
                              <TableHead class="min-w-0 flex-1 px-2.5">
                                <Text class="truncate text-[11px] font-medium text-muted-foreground">{t("models.name")}</Text>
                              </TableHead>
                              <TableHead class="w-[24%] shrink-0 px-2">
                                <Text class="truncate text-[11px] font-medium text-muted-foreground">{t("models.model")}</Text>
                              </TableHead>
                              <TableHead class="w-[368px] shrink-0 px-2">
                                <Text class="truncate text-[11px] font-medium text-muted-foreground">{t("models.actions")}</Text>
                              </TableHead>
                            </TableRow>
                          </TableHeader>
                          <TableBody>
                            <If when={group().models.length > 0} else={
                              <TableRow class="h-[38px] items-center">
                                <TableCell testID={`channels-empty-${group().id}`} class="px-2.5">
                                  <Text class="text-xs text-muted-foreground">{t("channels.noEnabledModels")}</Text>
                                </TableCell>
                              </TableRow>
                            }>
                              <Each of={group().models} key={row => row.id}>
                                {row => (
                                  <ModelLine row={row()} channel={channel()} price={props.price} editLimits={props.editLimits} onHistory={props.onHistory} disabled={props.editDisabled} switching={props.switching(row().id)}
                                    setDefault={() => props.setDefault(row().id)} clearDefault={props.clearDefault} test={() => props.test(row())} />
                                )}
                              </Each>
                            </If>
                          </TableBody>
                        </Table>
                      </View>
                    </TableCell>
                  </TableRow>
                </If>
              </TableBody>
            );
          }}
        </Each>
      </TableBody>
    </Table>
  );
}

function ModelLine(props: {
  row: ModelRow;
  channel?: ChannelRow;
  disabled: boolean;
  switching: boolean;
  setDefault: () => void;
  clearDefault: () => void;
  test: () => void;
  onHistory: (id: string) => void;
  price: (target: PricingTarget) => void;
  editLimits: (target: LimitsTarget) => void;
}) {
  const showId = () => props.row.model !== props.row.name;
  const historyLabel = () => [t("models.history"), props.channel?.name ?? t("channels.unassigned"), props.row.name, props.row.id].join(" · ");
  const modelName = () => [props.channel?.name, props.row.name, ...(showId() ? [props.row.model] : [])].join(" · ");
  const clearLabel = () => t("models.clearDefault", { name: modelName() });
  return (
    <TableRow testID={`models-row-${props.row.id}`} class={`h-[40px] items-center border-b border-border last:border-b-0 ${
      props.row.isDefault ? "bg-accent/60" : "hover:bg-muted/50"
    }`}>
      <TableCell class="min-w-0 flex-1 flex-row items-center gap-2 px-2.5">
        <If when={props.row.protocol === "anthropic"} else={
          <Image src={props.row.protocol === "gemini" ? providerIcon : openAiIcon} class="size-4 shrink-0" style={{ tintColor: token("foreground") }} />
        }>
          <Image src={claudeIcon} class="size-4 shrink-0" />
        </If>
        <Button testID={`models-history-${props.row.id}`} accessibilityLabel={historyLabel()} onPress={() => props.onHistory(props.row.id)}
          class="h-7 min-w-0 flex-1 flex-row items-center gap-1 rounded-md hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary"
          tooltip={
            <Tooltip class="max-w-[360px] gap-1 rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
              <Text class="text-[13px] font-medium text-foreground">{props.row.name}</Text>
              <If when={showId()}><Text class="font-mono text-xs text-muted-foreground">{props.row.model}</Text></If>
              <If when={props.row.protocol === "gemini"}><Text class="text-xs text-muted-foreground">{t("models.geminiLimit")}</Text></If>
              <Text class="text-xs text-primary">{t("models.history")} · {props.row.id}</Text>
            </Tooltip>
          }>
          <Text class="min-w-0 shrink truncate text-[13px] font-medium text-primary">{props.row.name}</Text>
          <Image src={rightIcon} class="size-3.5 shrink-0" style={{ tintColor: token("primary") }} />
        </Button>
      </TableCell>
      <TableCell class="w-[24%] min-w-0 shrink-0 px-2">
        <Text class="truncate font-mono text-xs text-muted-foreground">{showId() ? props.row.model : "—"}</Text>
      </TableCell>
      <TableCell class="w-[368px] shrink-0 flex-row items-center gap-1 px-2">
        <If when={props.channel}>
          <Button
            testID={`models-pricing-${props.row.id}`}
            accessibilityLabel={t("pricing.edit", { name: modelName() })}
            disabled={props.disabled}
            onPress={() => props.price({ id: props.row.id, name: modelName() })}
            class="h-[26px] w-[60px] shrink-0 items-center justify-center rounded-[7px] border border-border bg-card px-2 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-xs font-medium text-foreground">{t("pricing.action")}</Text>
          </Button>
          <Button
            testID={`models-limits-${props.row.id}`}
            accessibilityLabel={t("limits.edit", { name: modelName() })}
            disabled={props.disabled || !props.row.testVersion}
            onPress={() => props.editLimits({ id: props.row.id, name: modelName(), version: props.row.testVersion })}
            class="h-[26px] w-[60px] shrink-0 items-center justify-center rounded-[7px] border border-border bg-card px-2 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-xs font-medium text-foreground">{t("limits.action")}</Text>
          </Button>
        </If>
        <Button
          testID={`models-test-${props.row.id}`}
          accessibilityLabel={t("models.test", { name: props.row.name })}
          disabled={props.disabled}
          onPress={props.test}
          class="h-[26px] w-[68px] shrink-0 items-center justify-center rounded-[7px] border border-border bg-card px-2 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Text class="text-xs font-medium text-foreground">{t("settings.test")}</Text>
        </Button>
        <If when={props.row.isDefault} else={
          <Button
            testID={`models-set-default-${props.row.id}`}
            disabled={props.disabled}
            onPress={props.setDefault}
            class="h-[26px] min-w-0 flex-1 items-center justify-center rounded-[7px] px-1.5 hover:bg-accent disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="truncate text-xs font-medium text-primary">{props.switching ? t("models.saving") : t("models.setDefault")}</Text>
          </Button>
        }>
          <View testID={`models-default-${props.row.id}`} class="min-w-0 flex-1 flex-row items-center justify-center gap-1">
            <Image src={checkIcon} class="size-3.5 shrink-0" style={{ tintColor: token("primary") }} />
            <Text class="min-w-0 shrink truncate text-xs font-semibold text-primary">{t("models.defaultModel")}</Text>
            <Button testID={`models-clear-default-${props.row.id}`} disabled={props.disabled} onPress={props.clearDefault}
              accessibilityLabel={clearLabel()} tooltip={
                <Tooltip class="max-w-[360px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                  <Text class="text-xs text-foreground">{clearLabel()}</Text>
                </Tooltip>
              }
              class="size-6 shrink-0 items-center justify-center rounded-md hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Image src={closeIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
            </Button>
          </View>
        </If>
      </TableCell>
    </TableRow>
  );
}

export function Models(props: {
  channels: ChannelRow[];
  models: ModelRow[];
  onHistory: (id: string) => void;
  onTestHistory: (id: string) => void;
  onTestDetails: (receipt: ModelTestReceipt) => void;
  view: ModelView;
  testing: ModelTesting;
  pricing: PricingActions;
  limits: LimitsActions;
  discoverChannel: Gateway["discoverChannel"];
  saveChannel: SaveChannel;
  setDefault: (id: string) => Promise<boolean>;
  clearDefault: () => Promise<boolean>;
  setModelsEnabled: SaveModelBatch;
  reorderModels: (previous: string[], ordered: string[], dialogOpen: () => boolean) => Promise<boolean>;
}) {
  const { editing, ordering, batching, search, collapsed, confirming, limitsTarget } = props.view;
  const pricingTarget = signal<PricingTarget>();
  const switching = signal<string | null>(null);
  const activeChannel = computed(() => editing() === null ? undefined : props.channels.find(item => item.id === editing()) ?? undefined);
  const groups = computed<ChannelGroup[]>(() => {
    const byChannel = new Map<string, ChannelGroup>();
    for (const channel of props.channels) byChannel.set(channel.id, { id: channel.id, channel, models: [] });
    for (const row of props.models) {
      let group = byChannel.get(row.channelId);
      if (!group && row.channelId === "") {
        group = { id: "unassigned", models: [] };
        byChannel.set("", group);
      }
      group?.models.push(row);
    }
    const result = [...byChannel.values()];
    return result.some(group => !group.channel) ? result : result.filter(group => group.models.length || group.channel);
  });
  const filteredGroups = computed(() => {
    const query = search().trim().toLowerCase();
    return groups().flatMap(group => {
      const channel = group.channel;
      const channelMatched = !query || !!channel && [channel.name, channel.protocol, protocolLabel(channel.protocol), host(channel)]
        .some(value => value.toLowerCase().includes(query));
      const models = channelMatched ? group.models : group.models.filter(row =>
        [row.name, row.model, row.protocol, protocolLabel(row.protocol)].some(value => value.toLowerCase().includes(query)),
      );
      return models.length || channelMatched && channel ? [{ ...group, models }] : [];
    });
  });
  const preview = modelConfirmation(confirming, () => props.models);
  const target = computed(() => preview() ?? testedModel(props.models, props.testing.current()));
  const locked = () => props.testing.blocked() || confirming() !== null || switching() !== null || !!pricingTarget() || !!limitsTarget() || ordering() || batching();

  cleanup(() => {
    editing.set(null);
    limitsTarget.set(undefined);
    ordering.set(false);
    batching.set(false);
    confirming.set(null);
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

  return (
    <>
      <View class="min-h-0 flex-1 gap-2.5">
        <If when={props.testing.firstUse() && !target() && !search().trim() && groups().length > 0}>
          <Text role="text" testID="setup-choose" accessibilityLiveRegion="polite" class="shrink-0 text-[13px] text-muted-foreground">
            {modelSetup(props).step === "key" ? t("setup.keyHint") : props.models.length ? t("setup.choose") : t("setup.enableHint")}
          </Text>
        </If>
        <DetachedTest scope="models" models={props.models} testing={props.testing} />
        <If when={target()}>
          {model => (
            <View class="shrink-0 rounded-[14px] border border-border bg-card px-[18px] py-2.5">
              <ModelTest scope="models" model={model()} channel={props.channels.find(row => row.id === model().channelId)}
                testing={props.testing} confirming={!!preview()} onHistory={props.onTestHistory} onDetails={props.onTestDetails}
                setConfirming={() => confirming.set(null)} />
            </View>
          )}
        </If>
        <Scroll class="min-h-0 flex-1" contentClass="pb-4">
          <If when={filteredGroups().length > 0} else={
            <View class="items-center gap-2 rounded-[14px] border border-border bg-card px-5 py-9">
              <If when={props.models.length > 0 || props.channels.length > 0} else={
                <Text testID="models-empty" class="text-sm text-muted-foreground">{t("models.empty")}</Text>
              }>
                <If when={search().trim().length > 0} else={
                  <Text testID="models-empty" class="text-sm text-muted-foreground">{t("models.empty")}</Text>
                }>
                  <Text testID="models-no-results" class="text-sm text-muted-foreground">{t("models.noResults")}</Text>
                  <Button testID="models-reset" onPress={() => search.set("")} class="h-7 justify-center rounded-lg px-3 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                    <Text class="text-[13px] font-medium text-primary">{t("models.reset")}</Text>
                  </Button>
                </If>
              </If>
            </View>
          }>
            <View class="overflow-hidden rounded-[14px] border border-border bg-card">
              <ChannelTable groups={filteredGroups()} query={search().trim()} collapsed={collapsed()} editDisabled={locked()} onHistory={props.onHistory}
                edit={editing.set} toggle={toggleChannel} switching={id => switching() === id}
                setDefault={id => void setDefault(id)} clearDefault={() => void props.clearDefault()} test={confirming.set} price={pricingTarget.set} editLimits={limitsTarget.set} />
            </View>
          </If>
        </Scroll>
      </View>
      <If when={ordering()}>
        <ModelOrder models={props.models} channels={props.channels} blocked={props.testing.blocked()} save={props.reorderModels} close={() => ordering.set(false)} />
      </If>
      <If when={batching()}>
        <ModelBatch channels={props.channels} blocked={props.testing.blocked()} save={props.setModelsEnabled} close={() => batching.set(false)} />
      </If>
      <If when={pricingTarget()}>
        {target => <ModelPricingForm target={target()} pricing={props.pricing} close={() => pricingTarget.set(undefined)} />}
      </If>
      <If when={limitsTarget()}>
        {target => <ModelLimitsForm target={target()} limits={props.limits} close={() => limitsTarget.set(undefined)}
          stale={!props.models.some(row => row.id === target().id && row.testVersion === target().version)} />}
      </If>
      <If when={editing() !== null}>
        <ChannelForm channel={activeChannel()} discover={props.discoverChannel} save={props.saveChannel} close={saved => {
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
