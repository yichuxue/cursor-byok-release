import type { IconifyIcon } from "@iconify/react/offline";
import { useEffect, useMemo, useRef } from "react";
import Sortable from "sortablejs";
import type { Model, PluginModelDescriptor } from "../../shared/api";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import {
  addIcon,
  claudeIcon,
  dragIcon,
  editIcon,
  flatColorOrganizationIcon,
  openAiIcon,
  providerIcon,
  settingsIcon,
} from "../../shared/ui/icons";
import { TruncatedButton } from "../../shared/ui/TruncatedButton";
import { ScrollableContent } from "../../shared/virtual/ScrollableContent";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import styles from "./CursorSettings.module.scss";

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

type CursorModelWorkbenchProps = {
  models: Model[];
  pluginModels: PluginModelDescriptor[];
  channels: CursorModelChannel[];
  pluginChannels: PluginModelChannel[];
  selectedKey: string;
  searchQuery: string;
  disabled: boolean;
  caReady: boolean;
  defaultModelId: string | null;
  testingModelHashes: Set<string>;
  testResults: Map<string, CursorModelTestState>;
  onSelectChannel: (key: string) => void;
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

function matchesQuery(fields: Array<string | null | undefined>, normalized: string) {
  if (!normalized) return true;
  return fields.some((field) => field?.toLowerCase().includes(normalized));
}

export function CursorModelCards({
  models,
  pluginModels,
  channels,
  pluginChannels,
  selectedKey,
  searchQuery,
  disabled,
  caReady,
  defaultModelId,
  testingModelHashes,
  testResults,
  onSelectChannel,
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
  onReorder,
}: CursorModelWorkbenchProps) {
  const normalizedQuery = searchQuery.trim().toLowerCase();
  const activeChannel = useMemo(
    () => channels.find((channel) => channel.key === selectedKey) ?? null,
    [channels, selectedKey],
  );
  const activePluginChannel = useMemo(
    () => pluginChannels.find((channel) => channel.key === selectedKey) ?? null,
    [pluginChannels, selectedKey],
  );
  const isAllView = !activeChannel && !activePluginChannel;

  const visibleModels = useMemo(() => {
    const source = activeChannel ? activeChannel.models : isAllView ? models : [];
    if (!normalizedQuery) return source;
    return source.filter((model) => matchesQuery([
      model.display_name,
      model.model_id,
      model.group_name,
      providerDomain(model.base_url),
      model.type,
    ], normalizedQuery));
  }, [activeChannel, isAllView, models, normalizedQuery]);

  const visiblePluginModels = useMemo(() => {
    const source = activePluginChannel ? activePluginChannel.models : isAllView ? pluginModels : [];
    if (!normalizedQuery) return source;
    return source.filter((model) => matchesQuery([
      model.displayName,
      model.modelId,
      model.pluginName,
    ], normalizedQuery));
  }, [activePluginChannel, isAllView, normalizedQuery, pluginModels]);

  const totalModelCount = models.length + pluginModels.length;
  const globalMatchesCount = useMemo(() => {
    if (!normalizedQuery) return totalModelCount;
    const builtinHits = models.filter((model) => matchesQuery([
      model.display_name,
      model.model_id,
      model.group_name,
      providerDomain(model.base_url),
      model.type,
    ], normalizedQuery)).length;
    const pluginHits = pluginModels.filter((model) => matchesQuery([
      model.displayName,
      model.modelId,
      model.pluginName,
    ], normalizedQuery)).length;
    return builtinHits + pluginHits;
  }, [models, normalizedQuery, pluginModels, totalModelCount]);

  // 未处于搜索态时支持在「全部模型」或单个自定义渠道内拖拽排序
  const sortableEnabled = !normalizedQuery && !activePluginChannel && visibleModels.length > 1;
  const handleLocalReorder = (reorderedVisibleHashes: string[]) => {
    if (isAllView) {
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

  const activeTargets = activeChannel
    ? activeChannel.models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name }))
    : activePluginChannel
      ? activePluginChannel.models.map((model) => ({ model_hash: model.id, display_name: model.displayName }))
      : [];
  const activeChannelTesting = activeTargets.some((target) => testingModelHashes.has(target.model_hash));

  return (
    <div className={styles.workbench}>
      <Card as="aside" className={styles.sidebarCard} aria-label={t("渠道列表")}>
        <ScrollableContent className={styles.sidebarScroller} contentClassName={styles.sidebarContent}>
          <button
            type="button"
            className={[styles.channelItem, isAllView ? styles.channelItemActive : ""].filter(Boolean).join(" ")}
            aria-current={isAllView ? "true" : undefined}
            onClick={() => onSelectChannel("all")}
          >
            <span className={styles.channelIconWrap}>
              <Icon icon={providerIcon} size="1.05em" />
            </span>
            <span className={styles.channelText}>
              <span className={styles.channelName}>{t("全部模型")}</span>
              <span className={styles.channelSub}>{t("{count} 个渠道", { count: channels.length + pluginChannels.length })}</span>
            </span>
            <span className={styles.channelCount}>{totalModelCount}</span>
          </button>

          {channels.length > 0 && (
            <div className={styles.channelSection}>
              <div className={styles.channelSectionTitle}>{t("模型渠道")}</div>
              {channels.map((channel) => {
                const active = selectedKey === channel.key;
                return (
                  <button
                    key={channel.key}
                    type="button"
                    className={[styles.channelItem, active ? styles.channelItemActive : ""].filter(Boolean).join(" ")}
                    aria-current={active ? "true" : undefined}
                    onClick={() => onSelectChannel(channel.key)}
                  >
                    <span className={styles.channelIconWrap}>
                      <Icon icon={channel.icon} size="1.05em" />
                    </span>
                    <span className={styles.channelText}>
                      <span className={styles.channelNameRow}>
                        <span className={styles.channelName}>{channel.label}</span>
                        {channel.hasDefault && <i className={styles.defaultDot} title={t("包含默认模型")} aria-label={t("包含默认模型")} />}
                      </span>
                      <span className={styles.channelSub}>
                        {channel.hasCustomName
                          ? [channel.domain, channel.apiKeySummary].filter(Boolean).join(" · ")
                          : channel.apiKeySummary || channel.domain}
                      </span>
                    </span>
                    <span className={styles.channelCount}>{channel.models.length}</span>
                  </button>
                );
              })}
            </div>
          )}

          {pluginChannels.length > 0 && (
            <div className={styles.channelSection}>
              <div className={styles.channelSectionTitle}>{t("插件渠道")}</div>
              {pluginChannels.map((channel) => {
                const active = selectedKey === channel.key;
                return (
                  <button
                    key={channel.key}
                    type="button"
                    className={[styles.channelItem, active ? styles.channelItemActive : ""].filter(Boolean).join(" ")}
                    aria-current={active ? "true" : undefined}
                    onClick={() => onSelectChannel(channel.key)}
                  >
                    <span className={styles.channelIconWrap}>
                      {channel.icon ? <Icon src={channel.icon} size="1.05em" /> : <Icon icon={flatColorOrganizationIcon} size="1.05em" />}
                    </span>
                    <span className={styles.channelText}>
                      <span className={styles.channelNameRow}>
                        <span className={styles.channelName}>{channel.label}</span>
                        {channel.hasDefault && <i className={styles.defaultDot} title={t("包含默认模型")} aria-label={t("包含默认模型")} />}
                      </span>
                      <span className={styles.channelSub}>{t("插件提供")}</span>
                    </span>
                    <span className={styles.channelCount}>{channel.models.length}</span>
                  </button>
                );
              })}
            </div>
          )}
        </ScrollableContent>
      </Card>

      <Card as="section" className={styles.detailCard} aria-label={t("渠道模型列表")}>
        <div className={styles.detailHeader}>
          <div className={styles.detailTitleGroup}>
            <div className={styles.detailTitleRow}>
              {activeChannel && <Icon icon={activeChannel.icon} size="1.15em" />}
              {activePluginChannel && (activePluginChannel.icon
                ? <Icon src={activePluginChannel.icon} size="1.15em" />
                : <Icon icon={flatColorOrganizationIcon} size="1.15em" />)}
              <strong className={styles.detailTitle}>
                {activeChannel ? activeChannel.label : activePluginChannel ? activePluginChannel.label : t("全部模型")}
              </strong>
              <span className={styles.detailCountBadge}>
                {t("{count} 个模型", { count: visibleModels.length + visiblePluginModels.length })}
              </span>
            </div>
            <div className={styles.detailSubtitle}>
              {activeChannel ? (
                <>
                  <span>{activeChannel.baseUrlSummary}</span>
                  {activeChannel.apiKeySummary && <span>· Key: {activeChannel.apiKeySummary}</span>}
                  {activeChannel.protocols.length > 0 && <span>· {activeChannel.protocols.join(" / ")}</span>}
                </>
              ) : activePluginChannel ? (
                <span>{t("由已启用的插件提供，可在插件配置中管理凭据与模型列表")}</span>
              ) : (
                <span>
                  {sortableEnabled
                    ? t("拖动左侧手柄可调整模型在 Cursor 中的显示顺序")
                    : t("按渠道归类展示全部自定义模型与插件模型")}
                </span>
              )}
            </div>
          </div>

          <div className={styles.detailActions}>
            {activeChannel && (
              <>
                <button
                  type="button"
                  className={`${controls.secondary} ${controls.small}`}
                  disabled={disabled}
                  onClick={() => activeChannelTesting
                    ? onCancelChannelTests(activeTargets.map((item) => item.model_hash))
                    : onTestChannel(activeTargets)}
                >
                  {activeChannelTesting ? t("取消测试") : t("测试渠道")}
                </button>
                <button
                  type="button"
                  className={`${controls.secondary} ${controls.small}`}
                  disabled={disabled}
                  onClick={() => onChannelSettings(activeChannel)}
                >
                  <Icon icon={editIcon} size="0.95em" />
                  <span>{t("渠道设置")}</span>
                </button>
                <TooltipTrigger label={caReady ? t("复用当前渠道的地址与密钥添加新模型") : t("请先初始化 CA")}>
                  <button
                    type="button"
                    className={`${controls.primary} ${controls.small}`}
                    disabled={!caReady || disabled}
                    onClick={() => onAddInChannel(activeChannel)}
                  >
                    <Icon icon={addIcon} size="1em" />
                    <span>{t("添加模型")}</span>
                  </button>
                </TooltipTrigger>
              </>
            )}

            {activePluginChannel && (
              <>
                <button
                  type="button"
                  className={`${controls.secondary} ${controls.small}`}
                  disabled={disabled}
                  onClick={() => activeChannelTesting
                    ? onCancelChannelTests(activeTargets.map((item) => item.model_hash))
                    : onTestChannel(activeTargets)}
                >
                  {activeChannelTesting ? t("取消测试") : t("测试渠道")}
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
            )}
          </div>
        </div>

        <div className={styles.detailBody}>
          <ScrollableContent className={styles.detailScroller} contentClassName={styles.detailListWrap}>
            {visibleModels.length === 0 && visiblePluginModels.length === 0 ? (
              <div className={styles.emptyPanel}>
                <span>{normalizedQuery ? t("当前渠道下没有匹配的模型") : t("该渠道下暂无模型")}</span>
                <div className={styles.emptyActions}>
                  {normalizedQuery && !isAllView && globalMatchesCount > 0 && (
                    <button type="button" className={`${controls.secondary} ${controls.small}`} onClick={() => onSelectChannel("all")}>
                      {t("在全部模型中查看（{count}）", { count: globalMatchesCount })}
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
                    showChannelChip={isAllView}
                    disabled={disabled}
                    defaultModelId={defaultModelId}
                    testingModelHashes={testingModelHashes}
                    testResults={testResults}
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
                    {isAllView && visibleModels.length > 0 && (
                      <div className={styles.listDividerLabel}>{t("插件模型")}</div>
                    )}
                    {visiblePluginModels.map((model) => (
                      <PluginModelRow
                        key={model.id}
                        model={model}
                        showChannelChip={isAllView}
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
    </div>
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
      {models.map((model) => {
        const isDefault = model.model_hash === defaultModelId;
        const testing = testingModelHashes.has(model.model_hash);
        const result = testResults.get(model.model_hash);
        const channelLabel = model.group_name?.trim()
          || [providerDomain(model.base_url), maskApiKey(model.api_key)].filter(Boolean).join(" · ");
        return (
          <div
            key={model.model_hash}
            data-model-hash={model.model_hash}
            className={[styles.modelRow, isDefault ? styles.modelRowDefault : ""].filter(Boolean).join(" ")}
          >
            {sortableEnabled && (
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
            <div className={styles.modelRowMain}>
              <div className={styles.modelRowTop}>
                <span className={styles.modelRowNameText} title={model.display_name}>{model.display_name}</span>
                {isDefault && <span className={styles.defaultBadge}>{t("默认")}</span>}
                <CursorModelTestResult compact state={result} testing={testing} />
              </div>
              <div className={styles.modelRowMeta}>
                <span className={styles.modelRowModelId} title={model.model_id}>{model.model_id}</span>
                <span className={styles.metaChip}>
                  <Icon icon={model.type === "anthropic" ? claudeIcon : openAiIcon} size="0.95em" />
                  {model.type === "anthropic" ? "Anthropic" : "OpenAI"}
                </span>
                {model.context_window_tokens ? (
                  <span className={styles.metaChip}>{Math.round(model.context_window_tokens / 1000)}K</span>
                ) : null}
                {showChannelChip && (
                  <span className={styles.metaChip}>{channelLabel}</span>
                )}
              </div>
            </div>
            <div className={styles.modelRowActions}>
              {!isDefault && (
                <TruncatedButton size="small" disabled={disabled} label={t("设为默认")} onClick={() => onSetDefault(model.model_hash)} />
              )}
              <TruncatedButton size="small" disabled={disabled && !testing} label={testing ? t("取消") : t("测试")} onClick={() => onTest(model)} />
              <TruncatedButton size="small" disabled={disabled} label={t("编辑")} onClick={() => onEdit(model)} />
              <TruncatedButton size="small" disabled={disabled} label={t("复制")} onClick={() => onDuplicate(model)} />
              <TruncatedButton size="small" className={styles.deleteButton} disabled={disabled} label={t("删除")} onClick={() => onDelete(model)} />
            </div>
          </div>
        );
      })}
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
  return (
    <div className={[styles.modelRow, isDefault ? styles.modelRowDefault : ""].filter(Boolean).join(" ")}>
      <div className={styles.modelRowMain}>
        <div className={styles.modelRowTop}>
          <span className={styles.modelRowNameText} title={model.displayName}>{model.displayName}</span>
          {isDefault && <span className={styles.defaultBadge}>{t("默认")}</span>}
          <CursorModelTestResult compact state={result} testing={testing} />
        </div>
        <div className={styles.modelRowMeta}>
          <span className={styles.modelRowModelId} title={model.modelId}>{model.modelId}</span>
          {showChannelChip && <span className={styles.metaChip}>{model.pluginName}</span>}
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
