import type { IconifyIcon } from "@iconify/react/offline";
import { useEffect, useRef, useState } from "react";
import Sortable from "sortablejs";
import type { Model, PluginModelDescriptor } from "../../shared/api";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import {
  addIcon,
  chevronDownIcon,
  chevronRightIcon,
  claudeIcon,
  dragIcon,
  editIcon,
  flatColorOrganizationIcon,
  openAiIcon,
  settingsIcon,
} from "../../shared/ui/icons";
import { TruncatedButton } from "../../shared/ui/TruncatedButton";
import { ScrollableContent } from "../../shared/virtual/ScrollableContent";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import styles from "./CursorSettings.module.scss";

export type CursorModelViewTab = "models" | "channels";

export type CursorModelChannel = {
  key: string;
  label: string;
  hasCustomName: boolean;
  domain: string;
  baseUrlSummary: string;
  apiKeySummary: string;
  protocols: string[];
  icon: IconifyIcon;
  models: Model[];
  hasDefault: boolean;
};

export type PluginModelChannel = {
  key: string;
  pluginId: string;
  label: string;
  icon: string;
  models: PluginModelDescriptor[];
  hasDefault: boolean;
};

export function providerDomain(baseUrl: string) {
  const value = baseUrl.trim();
  try {
    return new URL(value).hostname.toLowerCase() || value;
  } catch {
    try {
      return new URL(`https://${value}`).hostname.toLowerCase() || value;
    } catch {
      return value;
    }
  }
}

export function maskApiKey(apiKey: string) {
  const value = apiKey.trim();
  if (!value) return "";
  if (value.length <= 8) return `${value.slice(0, 2)}…${value.slice(-2)}`;
  return `${value.slice(0, 4)}…${value.slice(-4)}`;
}

export function channelKeyForModel(model: Model) {
  const custom = model.group_name?.trim();
  if (custom) return `group:${custom.toLowerCase()}`;
  const normalizedUrl = model.base_url.trim().replace(/\/+$/, "").toLowerCase();
  return `cred:${normalizedUrl}\0${model.api_key.trim()}`;
}

export function channelBadgeLabel(model: Model) {
  return model.group_name?.trim()
    || [providerDomain(model.base_url), maskApiKey(model.api_key)].filter(Boolean).join(" · ");
}

export function buildModelChannels(models: Model[], defaultModelId: string | null): CursorModelChannel[] {
  const map = new Map<string, {
    key: string;
    label: string;
    hasCustomName: boolean;
    domains: Set<string>;
    apiKeys: Set<string>;
    protocols: Set<string>;
    models: Model[];
    hasDefault: boolean;
  }>();

  for (const model of models) {
    const key = channelKeyForModel(model);
    const domain = providerDomain(model.base_url);
    const customName = model.group_name?.trim() || "";
    const label = customName || domain;
    const protocol = model.type === "anthropic" ? "Anthropic" : "OpenAI";
    const apiKey = model.api_key.trim();
    const existing = map.get(key);
    if (existing) {
      existing.models.push(model);
      existing.domains.add(domain);
      if (apiKey) existing.apiKeys.add(apiKey);
      existing.protocols.add(protocol);
      if (model.model_hash === defaultModelId) existing.hasDefault = true;
    } else {
      map.set(key, {
        key,
        label,
        hasCustomName: Boolean(customName),
        domains: new Set([domain]),
        apiKeys: new Set(apiKey ? [apiKey] : []),
        protocols: new Set([protocol]),
        models: [model],
        hasDefault: model.model_hash === defaultModelId,
      });
    }
  }

  return [...map.values()].map((item) => {
    const domainList = [...item.domains];
    const domain = domainList[0] ?? "";
    const baseUrlSummary = domainList.length > 1
      ? t("{domain} 等 {count} 个地址", { domain, count: domainList.length })
      : domain;
    const apiKeyList = [...item.apiKeys];
    const apiKeySummary = apiKeyList.length === 0
      ? ""
      : apiKeyList.length === 1
        ? maskApiKey(apiKeyList[0])
        : t("{count} 个密钥", { count: apiKeyList.length });
    const icon = item.protocols.size === 1 && item.protocols.has("Anthropic")
      ? claudeIcon
      : item.protocols.size === 1 && item.protocols.has("OpenAI")
        ? openAiIcon
        : flatColorOrganizationIcon;
    return {
      key: item.key,
      label: item.label,
      hasCustomName: item.hasCustomName,
      domain,
      baseUrlSummary,
      apiKeySummary,
      protocols: [...item.protocols],
      icon,
      models: item.models,
      hasDefault: item.hasDefault,
    };
  });
}

export function buildPluginChannels(models: PluginModelDescriptor[], defaultModelId: string | null): PluginModelChannel[] {
  const groups: PluginModelChannel[] = [];
  for (const model of models) {
    let group = groups.find((candidate) => candidate.pluginId === model.pluginId);
    if (!group) {
      group = {
        key: `plugin:${model.pluginId}`,
        pluginId: model.pluginId,
        label: model.pluginName,
        icon: model.icon,
        models: [],
        hasDefault: false,
      };
      groups.push(group);
    }
    group.models.push(model);
    if (model.id === defaultModelId) group.hasDefault = true;
  }
  return groups;
}

function matchesQuery(fields: Array<string | null | undefined>, normalized: string) {
  if (!normalized) return true;
  return fields.some((field) => field?.toLowerCase().includes(normalized));
}

type CursorModelsPanelProps = {
  models: Model[];
  pluginModels: PluginModelDescriptor[];
  channels: CursorModelChannel[];
  pluginChannels: PluginModelChannel[];
  activeTab: CursorModelViewTab;
  channelFilter: string;
  searchQuery: string;
  disabled: boolean;
  caReady: boolean;
  defaultModelId: string | null;
  testingModelHashes: Set<string>;
  testResults: Map<string, CursorModelTestState>;
  onChannelFilterChange: (key: string) => void;
  onClearSearch: () => void;
  onAddInChannel: (channel: CursorModelChannel) => void;
  onChannelSettings: (channel: CursorModelChannel) => void;
  onTestChannel: (targets: Array<{ model_hash: string; display_name: string }>) => void;
  onCancelChannelTests: (modelHashes: string[]) => void;
  onTest: (model: Model) => void;
  onEdit: (model: Model) => void;
  onDuplicate: (model: Model) => void;
  onDelete: (model: Model) => void;
  onTestPluginModel: (model: PluginModelDescriptor) => void;
  onPluginSettings: () => void;
  onSetDefault: (modelId: string) => void;
  onReorder: (modelHashes: string[]) => void;
};

export function CursorModelCards(props: CursorModelsPanelProps) {
  if (props.activeTab === "channels") {
    return <ChannelListView {...props} />;
  }
  return <ModelListView {...props} />;
}

function ModelListView({
  models,
  pluginModels,
  channels,
  pluginChannels,
  channelFilter,
  searchQuery,
  disabled,
  defaultModelId,
  testingModelHashes,
  testResults,
  onChannelFilterChange,
  onClearSearch,
  onTest,
  onEdit,
  onDuplicate,
  onDelete,
  onTestPluginModel,
  onPluginSettings,
  onSetDefault,
  onReorder,
}: CursorModelsPanelProps) {
  const normalizedQuery = searchQuery.trim().toLowerCase();
  const activeChannel = channels.find((channel) => channel.key === channelFilter) ?? null;
  const activePluginChannel = pluginChannels.find((channel) => channel.key === channelFilter) ?? null;
  const isAll = !activeChannel && !activePluginChannel;

  const visibleModels = (activeChannel ? activeChannel.models : isAll ? models : []).filter((model) =>
    matchesQuery([
      model.display_name,
      model.model_id,
      model.group_name,
      providerDomain(model.base_url),
      model.type,
    ], normalizedQuery),
  );

  const visiblePluginModels = (activePluginChannel ? activePluginChannel.models : isAll ? pluginModels : []).filter((model) =>
    matchesQuery([
      model.displayName,
      model.modelId,
      model.pluginName,
    ], normalizedQuery),
  );

  const sortableEnabled = !normalizedQuery && !activePluginChannel && visibleModels.length > 1;
  const handleLocalReorder = (reorderedVisibleHashes: string[]) => {
    if (isAll) {
      onReorder(reorderedVisibleHashes);
      return;
    }
    const visibleSet = new Set(reorderedVisibleHashes);
    let cursor = 0;
    const merged = models.map((model) => (
      visibleSet.has(model.model_hash)
        ? reorderedVisibleHashes[cursor++]
        : model.model_hash
    ));
    onReorder(merged);
  };

  return (
    <Card as="section" className={styles.listCard} aria-label={t("模型列表")}>
      <div className={styles.listBody}>
        <ScrollableContent className={styles.listScroller} contentClassName={styles.listContent}>
          {visibleModels.length === 0 && visiblePluginModels.length === 0 ? (
            <div className={styles.emptyPanel}>
              <span>{normalizedQuery ? t("没有找到匹配的模型") : t("当前筛选下暂无模型")}</span>
              <div className={styles.emptyActions}>
                {!isAll && (
                  <button type="button" className={`${controls.secondary} ${controls.small}`} onClick={() => onChannelFilterChange("all")}>
                    {t("查看全部渠道")}
                  </button>
                )}
                {normalizedQuery && (
                  <button type="button" className={`${controls.secondary} ${controls.small}`} onClick={onClearSearch}>
                    {t("清空搜索")}
                  </button>
                )}
              </div>
            </div>
          ) : (
            <>
              {visibleModels.length > 0 && (
                <SortableModelList
                  models={visibleModels}
                  sortable={sortableEnabled}
                  showChannelChip={isAll}
                  disabled={disabled}
                  defaultModelId={defaultModelId}
                  testingModelHashes={testingModelHashes}
                  testResults={testResults}
                  onSelectChannelFilter={(key) => onChannelFilterChange(key)}
                  onTest={onTest}
                  onEdit={onEdit}
                  onDuplicate={onDuplicate}
                  onDelete={onDelete}
                  onSetDefault={onSetDefault}
                  onReorder={handleLocalReorder}
                />
              )}
              {visiblePluginModels.length > 0 && (
                <div className={styles.pluginRowsGroup}>
                  {isAll && visibleModels.length > 0 && (
                    <div className={styles.listDividerLabel}>{t("插件模型")}</div>
                  )}
                  {visiblePluginModels.map((model) => (
                    <PluginModelRow
                      key={model.id}
                      model={model}
                      showChannelChip={isAll}
                      disabled={disabled}
                      isDefault={model.id === defaultModelId}
                      testing={testingModelHashes.has(model.id)}
                      result={testResults.get(model.id)}
                      onTest={() => onTestPluginModel(model)}
                      onSettings={onPluginSettings}
                      onSetDefault={() => onSetDefault(model.id)}
                    />
                  ))}
                </div>
              )}
            </>
          )}
        </ScrollableContent>
      </div>
    </Card>
  );
}

function ChannelListView({
  channels,
  pluginChannels,
  searchQuery,
  disabled,
  caReady,
  defaultModelId,
  testingModelHashes,
  testResults,
  onClearSearch,
  onAddInChannel,
  onChannelSettings,
  onTestChannel,
  onCancelChannelTests,
  onTest,
  onEdit,
  onDuplicate,
  onDelete,
  onTestPluginModel,
  onPluginSettings,
  onSetDefault,
}: CursorModelsPanelProps) {
  const normalizedQuery = searchQuery.trim().toLowerCase();

  const filteredChannels = channels
    .map((channel) => {
      if (!normalizedQuery) return channel;
      const channelMatched = matchesQuery([channel.label, channel.domain, channel.apiKeySummary], normalizedQuery);
      const matchedModels = channelMatched
        ? channel.models
        : channel.models.filter((model) => matchesQuery([model.display_name, model.model_id, model.type], normalizedQuery));
      if (!matchedModels.length) return null;
      return { ...channel, models: matchedModels };
    })
    .filter((channel): channel is CursorModelChannel => channel !== null);

  const filteredPluginChannels = pluginChannels
    .map((channel) => {
      if (!normalizedQuery) return channel;
      const channelMatched = matchesQuery([channel.label], normalizedQuery);
      const matchedModels = channelMatched
        ? channel.models
        : channel.models.filter((model) => matchesQuery([model.displayName, model.modelId], normalizedQuery));
      if (!matchedModels.length) return null;
      return { ...channel, models: matchedModels };
    })
    .filter((channel): channel is PluginModelChannel => channel !== null);

  return (
    <div className={styles.channelsPane}>
      <ScrollableContent className={styles.listScroller} contentClassName={styles.channelsStack}>
        {filteredChannels.length === 0 && filteredPluginChannels.length === 0 ? (
          <Card className={styles.emptyCard}>
            <div className={styles.emptyPanel}>
              <span>{t("没有找到匹配的渠道")}</span>
              {normalizedQuery && (
                <button type="button" className={`${controls.secondary} ${controls.small}`} onClick={onClearSearch}>
                  {t("清空搜索")}
                </button>
              )}
            </div>
          </Card>
        ) : (
          <>
            {filteredChannels.map((channel) => {
              const targets = channel.models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name }));
              const testing = targets.some((target) => testingModelHashes.has(target.model_hash));
              return (
                <ChannelCard
                  key={channel.key}
                  icon={channel.icon}
                  title={channel.label}
                  count={channel.models.length}
                  hasDefault={channel.hasDefault}
                  subtitle={[
                    channel.baseUrlSummary,
                    channel.apiKeySummary ? `Key: ${channel.apiKeySummary}` : null,
                    channel.protocols.length ? channel.protocols.join(" / ") : null,
                  ].filter(Boolean).join(" · ")}
                  actions={
                    <>
                      <button
                        type="button"
                        className={`${controls.secondary} ${controls.small}`}
                        disabled={disabled}
                        onClick={() => testing
                          ? onCancelChannelTests(targets.map((item) => item.model_hash))
                          : onTestChannel(targets)}
                      >
                        {testing ? t("取消测试") : t("测试渠道")}
                      </button>
                      <button
                        type="button"
                        className={`${controls.secondary} ${controls.small}`}
                        disabled={disabled}
                        onClick={() => onChannelSettings(channel)}
                      >
                        <Icon icon={editIcon} size="0.95em" />
                        <span>{t("渠道设置")}</span>
                      </button>
                      <TooltipTrigger label={caReady ? t("复用当前渠道的地址与密钥添加新模型") : t("请先初始化 CA")}>
                        <button
                          type="button"
                          className={`${controls.primary} ${controls.small}`}
                          disabled={!caReady || disabled}
                          onClick={() => onAddInChannel(channel)}
                        >
                          <Icon icon={addIcon} size="1em" />
                          <span>{t("添加模型")}</span>
                        </button>
                      </TooltipTrigger>
                    </>
                  }
                >
                  {channel.models.map((model) => (
                    <StaticModelRow
                      key={model.model_hash}
                      model={model}
                      disabled={disabled}
                      isDefault={model.model_hash === defaultModelId}
                      testing={testingModelHashes.has(model.model_hash)}
                      result={testResults.get(model.model_hash)}
                      onTest={() => onTest(model)}
                      onEdit={() => onEdit(model)}
                      onDuplicate={() => onDuplicate(model)}
                      onDelete={() => onDelete(model)}
                      onSetDefault={() => onSetDefault(model.model_hash)}
                    />
                  ))}
                </ChannelCard>
              );
            })}

            {filteredPluginChannels.map((channel) => {
              const targets = channel.models.map((model) => ({ model_hash: model.id, display_name: model.displayName }));
              const testing = targets.some((target) => testingModelHashes.has(target.model_hash));
              return (
                <ChannelCard
                  key={channel.key}
                  icon={channel.icon ? undefined : flatColorOrganizationIcon}
                  iconSrc={channel.icon || undefined}
                  title={channel.label}
                  count={channel.models.length}
                  hasDefault={channel.hasDefault}
                  subtitle={t("由已启用的插件提供，可在插件配置中管理凭据与模型列表")}
                  actions={
                    <>
                      <button
                        type="button"
                        className={`${controls.secondary} ${controls.small}`}
                        disabled={disabled}
                        onClick={() => testing
                          ? onCancelChannelTests(targets.map((item) => item.model_hash))
                          : onTestChannel(targets)}
                      >
                        {testing ? t("取消测试") : t("测试渠道")}
                      </button>
                      <button
                        type="button"
                        className={`${controls.secondary} ${controls.small}`}
                        disabled={disabled}
                        onClick={onPluginSettings}
                      >
                        <Icon icon={settingsIcon} size="0.95em" />
                        <span>{t("插件设置")}</span>
                      </button>
                    </>
                  }
                >
                  {channel.models.map((model) => (
                    <PluginModelRow
                      key={model.id}
                      model={model}
                      showChannelChip={false}
                      disabled={disabled}
                      isDefault={model.id === defaultModelId}
                      testing={testingModelHashes.has(model.id)}
                      result={testResults.get(model.id)}
                      onTest={() => onTestPluginModel(model)}
                      onSettings={onPluginSettings}
                      onSetDefault={() => onSetDefault(model.id)}
                    />
                  ))}
                </ChannelCard>
              );
            })}
          </>
        )}
      </ScrollableContent>
    </div>
  );
}

function ChannelCard({
  icon,
  iconSrc,
  title,
  count,
  hasDefault,
  subtitle,
  actions,
  children,
}: {
  icon?: IconifyIcon;
  iconSrc?: string;
  title: string;
  count: number;
  hasDefault: boolean;
  subtitle: string;
  actions: React.ReactNode;
  children: React.ReactNode;
}) {
  const [open, setOpen] = useState(true);
  return (
    <Card as="section" className={styles.channelCard}>
      <div className={styles.channelCardHeader}>
        <button
          type="button"
          className={styles.channelCardToggle}
          aria-expanded={open}
          onClick={() => setOpen((current) => !current)}
        >
          <span className={styles.channelChevron}>
            <Icon icon={open ? chevronDownIcon : chevronRightIcon} size="1em" />
          </span>
          <span className={styles.channelIconWrap}>
            {icon && <Icon icon={icon} size="1em" />}
            {iconSrc && <Icon src={iconSrc} size="1em" />}
          </span>
          <strong className={styles.channelCardTitle} title={title}>{title}</strong>
          <span className={styles.detailCountBadge}>{count}</span>
          {hasDefault && <i className={styles.defaultDot} title={t("包含默认模型")} aria-label={t("包含默认模型")} />}
          {subtitle && <span className={styles.channelCardSubtitle} title={subtitle}>{subtitle}</span>}
        </button>
        <div className={styles.channelCardActions}>{actions}</div>
      </div>
      {open && <div className={styles.channelCardBody}>{children}</div>}
    </Card>
  );
}

function SortableModelList({
  models,
  sortable: sortableEnabled,
  showChannelChip,
  disabled,
  defaultModelId,
  testingModelHashes,
  testResults,
  onSelectChannelFilter,
  onTest,
  onEdit,
  onDuplicate,
  onDelete,
  onSetDefault,
  onReorder,
}: {
  models: Model[];
  sortable: boolean;
  showChannelChip: boolean;
  disabled: boolean;
  defaultModelId: string | null;
  testingModelHashes: Set<string>;
  testResults: Map<string, CursorModelTestState>;
  onSelectChannelFilter: (channelKey: string) => void;
  onTest: (model: Model) => void;
  onEdit: (model: Model) => void;
  onDuplicate: (model: Model) => void;
  onDelete: (model: Model) => void;
  onSetDefault: (modelId: string) => void;
  onReorder: (modelHashes: string[]) => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const sortable = useRef<Sortable | null>(null);
  const currentModels = useRef(models);
  const reorder = useRef(onReorder);
  currentModels.current = models;
  reorder.current = onReorder;

  useEffect(() => {
    if (!sortableEnabled || !container.current) return;
    sortable.current = Sortable.create(container.current, {
      animation: 160,
      dataIdAttr: "data-model-hash",
      draggable: `.${styles.modelRow}`,
      handle: `.${styles.rowSortHandle}`,
      ghostClass: styles.sortGhost,
      chosenClass: styles.sortChosen,
      dragClass: styles.sortDragging,
      forceFallback: true,
      fallbackOnBody: true,
      fallbackTolerance: 3,
      onEnd: (event) => {
        const oldIndex = event.oldDraggableIndex ?? event.oldIndex;
        const newIndex = event.newDraggableIndex ?? event.newIndex;
        if (typeof oldIndex !== "number"
          || typeof newIndex !== "number"
          || oldIndex === newIndex) {
          sortable.current?.sort(currentModels.current.map((model) => model.model_hash), false);
          return;
        }
        const reordered = currentModels.current.slice();
        const [moved] = reordered.splice(oldIndex, 1);
        if (!moved || newIndex < 0 || newIndex > reordered.length) {
          sortable.current?.sort(currentModels.current.map((model) => model.model_hash), false);
          return;
        }
        reordered.splice(newIndex, 0, moved);
        reorder.current(reordered.map((model) => model.model_hash));
      },
    });
    return () => {
      sortable.current?.destroy();
      sortable.current = null;
    };
  }, [sortableEnabled]);

  useEffect(() => {
    sortable.current?.option("disabled", disabled);
    sortable.current?.sort(models.map((model) => model.model_hash), false);
  }, [disabled, models]);

  return (
    <div ref={container} className={styles.modelList}>
      {models.map((model) => (
        <StaticModelRow
          key={model.model_hash}
          model={model}
          sortable={sortableEnabled}
          showChannelChip={showChannelChip}
          disabled={disabled}
          isDefault={model.model_hash === defaultModelId}
          testing={testingModelHashes.has(model.model_hash)}
          result={testResults.get(model.model_hash)}
          onSelectChannelFilter={showChannelChip ? () => onSelectChannelFilter(channelKeyForModel(model)) : undefined}
          onTest={() => onTest(model)}
          onEdit={() => onEdit(model)}
          onDuplicate={() => onDuplicate(model)}
          onDelete={() => onDelete(model)}
          onSetDefault={() => onSetDefault(model.model_hash)}
        />
      ))}
    </div>
  );
}

function StaticModelRow({
  model,
  sortable = false,
  showChannelChip = false,
  disabled,
  isDefault,
  testing,
  result,
  onSelectChannelFilter,
  onTest,
  onEdit,
  onDuplicate,
  onDelete,
  onSetDefault,
}: {
  model: Model;
  sortable?: boolean;
  showChannelChip?: boolean;
  disabled: boolean;
  isDefault: boolean;
  testing: boolean;
  result: CursorModelTestState | undefined;
  onSelectChannelFilter?: () => void;
  onTest: () => void;
  onEdit: () => void;
  onDuplicate: () => void;
  onDelete: () => void;
  onSetDefault: () => void;
}) {
  const channelLabel = channelBadgeLabel(model);
  const showModelId = model.model_id && model.model_id !== model.display_name;
  return (
    <div
      data-model-hash={model.model_hash}
      className={[styles.modelRow, isDefault ? styles.modelRowDefault : ""].filter(Boolean).join(" ")}
    >
      {sortable && (
        <button
          type="button"
          className={styles.rowSortHandle}
          disabled={disabled}
          aria-label={t("拖动排序")}
          title={t("拖动排序")}
        >
          <Icon icon={dragIcon} size="1.05em" />
        </button>
      )}
      <span
        className={styles.modelTypeIcon}
        title={model.type === "anthropic" ? "Anthropic" : "OpenAI"}
        aria-hidden="true"
      >
        <Icon icon={model.type === "anthropic" ? claudeIcon : openAiIcon} size="1em" />
      </span>
      <div className={styles.modelRowMain}>
        <span className={styles.modelRowNameText} title={model.display_name}>{model.display_name}</span>
        {isDefault && <span className={styles.defaultBadge}>{t("默认")}</span>}
        <CursorModelTestResult compact state={result} testing={testing} />
        <div className={styles.modelRowExtras}>
          {showModelId && (
            <span className={styles.modelRowModelId} title={model.model_id}>{model.model_id}</span>
          )}
          {showChannelChip && (
            onSelectChannelFilter ? (
              <button
                type="button"
                className={styles.channelChipButton}
                title={t("按渠道筛选：{channel}", { channel: channelLabel })}
                onClick={onSelectChannelFilter}
              >
                {channelLabel}
              </button>
            ) : (
              <span className={styles.metaChip} title={channelLabel}>{channelLabel}</span>
            )
          )}
        </div>
      </div>
      <div className={styles.modelRowActions}>
        {!isDefault && (
          <TruncatedButton size="small" disabled={disabled} label={t("设为默认")} onClick={onSetDefault} />
        )}
        <TruncatedButton size="small" disabled={disabled && !testing} label={testing ? t("取消") : t("测试")} onClick={onTest} />
        <TruncatedButton size="small" disabled={disabled} label={t("编辑")} onClick={onEdit} />
        <TruncatedButton size="small" disabled={disabled} label={t("复制")} onClick={onDuplicate} />
        <TruncatedButton size="small" className={styles.deleteButton} disabled={disabled} label={t("删除")} onClick={onDelete} />
      </div>
    </div>
  );
}

function PluginModelRow({
  model,
  showChannelChip,
  disabled,
  isDefault,
  testing,
  result,
  onTest,
  onSettings,
  onSetDefault,
}: {
  model: PluginModelDescriptor;
  showChannelChip: boolean;
  disabled: boolean;
  isDefault: boolean;
  testing: boolean;
  result: CursorModelTestState | undefined;
  onTest: () => void;
  onSettings: () => void;
  onSetDefault: () => void;
}) {
  const showModelId = model.modelId && model.modelId !== model.displayName;
  return (
    <div className={[styles.modelRow, isDefault ? styles.modelRowDefault : ""].filter(Boolean).join(" ")}>
      <span className={styles.modelTypeIcon} aria-hidden="true">
        {model.icon ? <Icon src={model.icon} size="1em" /> : <Icon icon={flatColorOrganizationIcon} size="1em" />}
      </span>
      <div className={styles.modelRowMain}>
        <span className={styles.modelRowNameText} title={model.displayName}>{model.displayName}</span>
        {isDefault && <span className={styles.defaultBadge}>{t("默认")}</span>}
        <CursorModelTestResult compact state={result} testing={testing} />
        <div className={styles.modelRowExtras}>
          {showModelId && (
            <span className={styles.modelRowModelId} title={model.modelId}>{model.modelId}</span>
          )}
          {showChannelChip && <span className={styles.metaChip} title={model.pluginName}>{model.pluginName}</span>}
        </div>
      </div>
      <div className={styles.modelRowActions}>
        {!isDefault && <TruncatedButton size="small" disabled={disabled} label={t("设为默认")} onClick={onSetDefault} />}
        <TruncatedButton size="small" disabled={disabled && !testing} label={testing ? t("取消") : t("测试")} onClick={onTest} />
        <TruncatedButton size="small" disabled={disabled} label={t("设置")} onClick={onSettings} />
      </div>
    </div>
  );
}
