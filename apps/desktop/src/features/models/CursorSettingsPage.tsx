import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { api, configuredPluginModels, type Model, type ModelInput } from "../../shared/api";
import { CursorCaGate, CursorCaProvider, CursorModelGate, CursorModelProvider } from "./CursorGates";
import {
  buildModelChannels,
  buildPluginChannels,
  channelKeyForModel,
  CursorModelCards,
  type CursorModelChannel,
  type CursorModelViewTab,
} from "./CursorModelCards";
import { emptyCursorModelDraft, type CursorModelDraft } from "./cursorModelDraft";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import styles from "./CursorSettings.module.scss";
import { PageContent } from "../../shell/layout/PageContent";
import { LegacyModelImport } from "./LegacyModelImport";
import { Card } from "../../shared/ui/Card";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { Modal } from "../../shared/ui/Modal";
import { Select } from "../../shared/ui/Select";
import { Switch } from "../../shared/ui/Switch";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { addIcon, editIcon, searchIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import { PageActions } from "../../shell/PageActions";
import { appStore, useAppStore } from "../../shared/store/appStore";

const CursorModelEditor = lazy(() => import("./CursorModelEditor").then((module) => ({ default: module.CursorModelEditor })));

export function CursorSettingsPage() {
  const { models, defaultModelId, cursorHarness, cursorBusy, plugins, ports } = useAppStore();
  const navigate = useNavigate();
  const message = useMessage();
  const [draft, setDraft] = useState<CursorModelDraft | null>(null);
  const [editing, setEditing] = useState<Model | null>(null);
  const [modelOptions, setModelOptions] = useState<string[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [caCommand, setCaCommand] = useState<string | null>(null);
  const [waitingForCaRefresh, setWaitingForCaRefresh] = useState(false);
  const [deleting, setDeleting] = useState<Model | null>(null);
  const [confirmDisableTakeover, setConfirmDisableTakeover] = useState(false);
  const [testingModelHashes, setTestingModelHashes] = useState<Set<string>>(() => new Set());
  const [modelTestResults, setModelTestResults] = useState<Map<string, CursorModelTestState>>(() => new Map());
  const [savingAndTesting, setSavingAndTesting] = useState(false);
  const [batchTesting, setBatchTesting] = useState(false);
  const [activeTab, setActiveTab] = useState<CursorModelViewTab>("models");
  const [channelFilter, setChannelFilter] = useState<string>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [settingsChannel, setSettingsChannel] = useState<CursorModelChannel | null>(null);
  const [channelNameDraft, setChannelNameDraft] = useState("");
  const [channelBaseUrlDraft, setChannelBaseUrlDraft] = useState("");
  const [channelApiKeyDraft, setChannelApiKeyDraft] = useState("");
  const [channelSettingsBusy, setChannelSettingsBusy] = useState(false);
  const activeModelTests = useRef(new Map<string, { testId: string; controller: AbortController; cancelling: boolean }>());
  const caReady = cursorHarness?.ca === "ready";
  const cursorTakenOver = cursorHarness?.settings_applied ?? false;
  const takeoverLabel = cursorTakenOver ? t("关闭接管Cursor") : t("开启接管Cursor");
  const pluginModels = useMemo(() => configuredPluginModels(plugins), [plugins]);
  const channels = useMemo(() => buildModelChannels(models, defaultModelId), [defaultModelId, models]);
  const pluginChannels = useMemo(() => buildPluginChannels(pluginModels, defaultModelId), [defaultModelId, pluginModels]);
  const testTargets = useMemo(() => [
    ...models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name })),
    ...pluginModels.map((model) => ({ model_hash: model.id, display_name: model.displayName })),
  ], [models, pluginModels]);
  const defaultModelName = defaultModelId
    ? models.find((m) => m.model_hash === defaultModelId)?.display_name
      ?? pluginModels.find((m) => m.id === defaultModelId)?.displayName
      ?? null
    : null;
  const activeFilterChannel = useMemo(
    () => channels.find((channel) => channel.key === channelFilter) ?? null,
    [channelFilter, channels],
  );
  const channelFilterOptions = useMemo(() => [
    { value: "all", label: t("全部渠道（{count}）", { count: testTargets.length }) },
    ...channels.map((channel) => ({
      value: channel.key,
      label: channel.hasCustomName
        ? `${channel.label} (${channel.models.length})`
        : `${channel.label}${channel.apiKeySummary ? ` · ${channel.apiKeySummary}` : ""} (${channel.models.length})`,
    })),
    ...pluginChannels.map((channel) => ({
      value: channel.key,
      label: `${channel.label} (${channel.models.length})`,
    })),
  ], [channels, pluginChannels, testTargets.length]);

  useEffect(() => {
    if (channelFilter === "all") return;
    const exists = channels.some((item) => item.key === channelFilter)
      || pluginChannels.some((item) => item.key === channelFilter);
    if (!exists) setChannelFilter("all");
  }, [channelFilter, channels, pluginChannels]);

  useEffect(() => {
    if (caCommand) void api.copyCursorText(caCommand);
  }, [caCommand]);

  const initializeCa = async () => {
    const status = await appStore.initializeCursorCa();
    if (status?.ca === "untrusted" && status.ca_install_command) setCaCommand(status.ca_install_command);
  };
  const openNew = () => {
    const next = emptyCursorModelDraft();
    next.model.sort_order = models.length + 1;
    setEditing(null);
    setModelOptions([]);
    setDraft(next);
  };
  const openNewInChannel = (channel: CursorModelChannel) => {
    const template = channel.models[0];
    if (!template) {
      openNew();
      return;
    }
    const next = emptyCursorModelDraft();
    next.providerId = `builtin/${template.type}`;
    next.model = {
      ...next.model,
      sort_order: models.length + 1,
      group_name: template.group_name?.trim() || channel.label,
      type: template.type,
      base_url: template.base_url,
      use_full_url: template.use_full_url,
      api_key: template.api_key,
      tooltip_data: template.tooltip_data || channel.label,
      openai_endpoint: template.openai_endpoint,
      custom_headers_enabled: template.custom_headers_enabled,
      custom_headers: { ...template.custom_headers },
      anthropic_thinking_effort: template.type === "anthropic" ? (template.anthropic_thinking_effort || "xhigh") : null,
    };
    next.customHeadersText = JSON.stringify(template.custom_headers, null, 2);
    setEditing(null);
    setModelOptions([]);
    setDraft(next);
  };
  const openEdit = (model: Model) => {
    setEditing(model);
    setModelOptions([model.model_id]);
    setDraft({
      providerId: `builtin/${model.type}`,
      model: modelInput(model),
      openAIExtraParamsText: JSON.stringify(model.openai_extra_params, null, 2),
      customHeadersText: JSON.stringify(model.custom_headers, null, 2),
      anthropicExtraParamsText: JSON.stringify(model.anthropic_extra_params, null, 2),
    });
  };
  const discover = async (): Promise<boolean> => {
    if (!draft) return false;
    setDiscovering(true);
    try {
      const custom_headers = parseHeaders(draft.customHeadersText);
      const result = await api.discoverModels({
        type: draft.model.type,
        base_url: draft.model.base_url.trim(),
        api_key: draft.model.api_key.trim(),
        custom_headers_enabled: draft.model.custom_headers_enabled,
        custom_headers,
      });
      setModelOptions([...new Set(result.models)]);
      return true;
    } catch (cause) {
      message(errorText(cause));
      return false;
    } finally {
      setDiscovering(false);
    }
  };
  const persist = async (): Promise<Model | null> => {
    if (!draft) return null;
    const input = draftInput(draft);
    if (editing) return appStore.updateCursorModel(editing.model_hash, input);
    const created = (await appStore.createModels([input]))?.[0] ?? null;
    if (created && channelFilter !== "all") {
      setChannelFilter(channelKeyForModel(created));
    }
    return created;
  };
  const save = async () => {
    try {
      if (await persist()) {
        setDraft(null);
        setEditing(null);
      }
    } catch (cause) {
      message(errorText(cause));
    }
  };
  const cancelModelTest = async (modelHash: string) => {
    const active = activeModelTests.current.get(modelHash);
    if (!active || active.cancelling) return;
    active.cancelling = true;
    active.controller.abort();
    try {
      await api.cancelModelTest(modelHash, active.testId);
    } catch (cause) {
      message(t("取消测试失败：{error}", { error: errorText(cause) }), { duration: 5000 });
    }
  };
  const cancelModelTests = async (modelHashes: string[]) => {
    await Promise.all(modelHashes.map((modelHash) => cancelModelTest(modelHash)));
  };
  const cancelAllModelTests = async () => {
    await cancelModelTests([...activeModelTests.current.keys()]);
  };
  const testModel = async (model: { model_hash: string; display_name: string }, notify = true): Promise<"success" | "failure" | "cancelled"> => {
    if (activeModelTests.current.has(model.model_hash)) {
      await cancelModelTest(model.model_hash);
      return "cancelled";
    }
    const active = { testId: crypto.randomUUID(), controller: new AbortController(), cancelling: false };
    activeModelTests.current.set(model.model_hash, active);
    setTestingModelHashes((current) => new Set(current).add(model.model_hash));
    try {
      const result = await api.testModel(model.model_hash, active.testId, active.controller.signal);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "success", result }));
      if (notify) message(t("模型 {model} 连通性测试成功（{duration} ms）", { model: model.display_name, duration: result.duration_ms }));
      return "success";
    } catch (cause) {
      if (active.cancelling || active.controller.signal.aborted) {
        setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "cancelled" }));
        return "cancelled";
      }
      const error = errorText(cause);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "error", error }));
      if (notify) message(t("连通性测试失败：{error}", { error }), { duration: 5000 });
      return "failure";
    } finally {
      if (activeModelTests.current.get(model.model_hash) === active) activeModelTests.current.delete(model.model_hash);
      setTestingModelHashes((current) => {
        const next = new Set(current);
        next.delete(model.model_hash);
        return next;
      });
    }
  };
  const saveAndTest = async () => {
    setSavingAndTesting(true);
    let saved: Model | null = null;
    try {
      saved = await persist();
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingAndTesting(false);
    }
    if (!saved) return;
    setEditing(saved);
    await testModel(saved);
    await appStore.refresh();
  };
  const testBatchModels = async (targets: Array<{ model_hash: string; display_name: string }>, trackGlobal: boolean) => {
    if (!targets.length) return;
    if (trackGlobal) setBatchTesting(true);
    try {
      const results = await Promise.all(targets.map((model) => testModel(model, false)));
      const successful = results.filter((result) => result === "success").length;
      const failed = results.filter((result) => result === "failure").length;
      const cancelled = results.filter((result) => result === "cancelled").length;
      message(cancelled > 0
        ? t("连通性测试已取消：成功 {successful}，失败 {failed}", { successful, failed })
        : failed === 0
          ? t("全部 {count} 个模型连通性测试成功", { count: targets.length })
          : t("连通性测试完成：成功 {successful}，失败 {failed}", { successful, failed }),
      { duration: failed === 0 && cancelled === 0 ? 2400 : 5000 });
    } finally {
      if (trackGlobal) setBatchTesting(false);
    }
  };
  const testAllModels = async () => {
    if (!testTargets.length || batchTesting) return;
    await testBatchModels(testTargets, true);
  };
  const duplicateModel = async (model: Model) => {
    const names = new Set(models.map((item) => item.display_name));
    const baseName = t("{name} 副本", { name: model.display_name });
    let displayName = baseName;
    let suffix = 2;
    while (names.has(displayName)) {
      displayName = `${baseName} ${suffix}`;
      suffix += 1;
    }
    const created = await appStore.createModels([{
      ...modelInput(model),
      sort_order: models.length + 1,
      display_name: displayName,
    }]);
    if (created) message(t("模型已复制"));
  };
  const openChannelSettings = (channel: CursorModelChannel) => {
    setChannelNameDraft(channel.models.find((model) => model.group_name?.trim())?.group_name?.trim() ?? "");
    setChannelBaseUrlDraft(sharedValue(channel.models.map((model) => model.base_url)) ?? "");
    setChannelApiKeyDraft(sharedValue(channel.models.map((model) => model.api_key)) ?? "");
    setSettingsChannel(channel);
  };
  const saveChannelSettings = async () => {
    if (!settingsChannel) return;
    const group_name = channelNameDraft.trim() || null;
    const base_url = channelBaseUrlDraft.trim();
    const api_key = channelApiKeyDraft.trim();
    setChannelSettingsBusy(true);
    try {
      for (const model of settingsChannel.models) {
        const input: ModelInput = {
          ...modelInput(model),
          group_name,
          ...(base_url ? { base_url } : {}),
          ...(api_key ? { api_key } : {}),
        };
        if (input.group_name === (model.group_name ?? null)
          && input.base_url === model.base_url
          && input.api_key === model.api_key) continue;
        await api.updateModel(model.model_hash, input);
      }
      await appStore.refresh();
      if (channelFilter === settingsChannel.key) {
        const sample = settingsChannel.models[0];
        const nextBaseUrl = (base_url || sample?.base_url || "").trim().replace(/\/+$/, "").toLowerCase();
        const nextApiKey = (api_key || sample?.api_key || "").trim();
        const nextKey = group_name
          ? `group:${group_name.toLowerCase()}`
          : `cred:${nextBaseUrl}\0${nextApiKey}`;
        setChannelFilter(nextKey);
      }
      setSettingsChannel(null);
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setChannelSettingsBusy(false);
    }
  };
  const reorderModels = useCallback(async (modelHashes: string[]) => {
    if (!await appStore.reorderCursorModels(modelHashes)) {
      message(appStore.getSnapshot().error || t("排序失败"));
    }
  }, [message]);

  const refreshCa = async () => {
    await appStore.refresh();
    if (appStore.getSnapshot().cursorHarness?.ca !== "ready") setWaitingForCaRefresh(false);
  };
  const openCaTerminal = () => {
    if (caCommand) void api.openCursorCaInstallTerminal(caCommand).catch((cause) => message(errorText(cause)));
    setCaCommand(null);
    setWaitingForCaRefresh(true);
  };

  const takeoverMetaParts = [
    defaultModelName ? t("默认路由至 {model}", { model: defaultModelName }) : t("尚未指定默认模型"),
    ports.proxy_port > 0 ? t("本地代理 :{port}", { port: ports.proxy_port }) : null,
    cursorHarness ? (caReady ? t("CA 证书已信任") : t("CA 待初始化")) : null,
  ].filter(Boolean).join(" · ");

  const caNeedsAction = cursorHarness !== null && !caReady;
  const caInstalledLocally = cursorHarness?.ca === "untrusted";
  const canAddModel = caReady || testTargets.length > 0;

  const takeoverBanner = (
    <Card className={styles.takeoverBanner}>
      <div className={styles.takeoverLeft}>
        <TooltipTrigger label={takeoverLabel}>
          <Switch
            checked={cursorTakenOver}
            disabled={cursorBusy || (!cursorTakenOver && !caReady)}
            label={takeoverLabel}
            onChange={(enabled) => {
              if (enabled) {
                void appStore.setCursorEnabled(true).then((status) => {
                  if (status?.settings_applied) {
                    message(t("已开启 Cursor 接管；若现有窗口未立即生效，重启一次 Cursor 即可"));
                  }
                });
              } else {
                setConfirmDisableTakeover(true);
              }
            }}
          />
        </TooltipTrigger>
        <div className={styles.takeoverInfo}>
          <strong>{cursorTakenOver ? t("Cursor 接管已开启") : t("Cursor 接管未开启")}</strong>
          <span>{takeoverMetaParts}</span>
        </div>
      </div>
      {(testTargets.length > 0 || caNeedsAction) && (
        <div className={styles.takeoverRight}>
          {caNeedsAction && testTargets.length > 0 && (
            <button
              type="button"
              className={`${controls.secondary} ${controls.small}`}
              disabled={cursorBusy}
              onClick={() => void (waitingForCaRefresh ? refreshCa() : initializeCa())}
            >
              {cursorBusy
                ? t("刷新中…")
                : waitingForCaRefresh
                  ? t("我已初始化，刷新")
                  : caInstalledLocally
                    ? t("打开终端安装 CA")
                    : t("初始化 CA")}
            </button>
          )}
          {testTargets.length > 0 && (
            <div className={styles.viewSegments} role="tablist" aria-label={t("模型与渠道视图")}>
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "models"}
                aria-pressed={activeTab === "models"}
                onClick={() => setActiveTab("models")}
              >
                <span>{t("模型列表")}</span>
                <span className={styles.segmentCount}>{testTargets.length}</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "channels"}
                aria-pressed={activeTab === "channels"}
                onClick={() => setActiveTab("channels")}
              >
                <span>{t("渠道管理")}</span>
                <span className={styles.segmentCount}>{channels.length + pluginChannels.length}</span>
              </button>
            </div>
          )}
        </div>
      )}
    </Card>
  );

  const activeFilterTargets = activeFilterChannel
    ? activeFilterChannel.models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name }))
    : [];
  const activeFilterTesting = activeFilterTargets.some((target) => testingModelHashes.has(target.model_hash));

  const filterBar = testTargets.length > 0 && activeTab === "models" && (channels.length + pluginChannels.length > 1 || activeFilterChannel !== null) ? (
    <div className={styles.toolbarRow}>
      <div className={styles.toolbarLeft}>
        <div className={styles.channelSelectWrap}>
          <Select
            value={channelFilter}
            ariaLabel={t("按渠道筛选")}
            options={channelFilterOptions}
            onChange={setChannelFilter}
          />
        </div>
        {!searchQuery.trim() && models.length > 1 && channelFilter === "all" && (
          <span className={styles.toolbarHint}>{t("拖动左侧手柄可调整 Cursor 中的显示顺序")}</span>
        )}
      </div>
      {activeFilterChannel && (
        <div className={styles.toolbarActions}>
          <button
            type="button"
            className={`${controls.secondary} ${controls.small}`}
            disabled={cursorBusy}
            onClick={() => activeFilterTesting
              ? void cancelModelTests(activeFilterTargets.map((item) => item.model_hash))
              : void testBatchModels(activeFilterTargets, false)}
          >
            {activeFilterTesting ? t("取消测试") : t("测试渠道")}
          </button>
          <button
            type="button"
            className={`${controls.secondary} ${controls.small}`}
            disabled={cursorBusy}
            onClick={() => openChannelSettings(activeFilterChannel)}
          >
            <Icon icon={editIcon} size="0.95em" />
            <span>{t("渠道设置")}</span>
          </button>
          <TooltipTrigger label={canAddModel ? t("复用当前渠道的地址与密钥添加新模型") : t("请先初始化 CA")}>
            <button
              type="button"
              className={`${controls.primary} ${controls.small}`}
              disabled={!canAddModel || cursorBusy}
              onClick={() => openNewInChannel(activeFilterChannel)}
            >
              <Icon icon={addIcon} size="1em" />
              <span>{t("此渠道加模型")}</span>
            </button>
          </TooltipTrigger>
        </div>
      )}
    </div>
  ) : null;

  const mainPanel = (
    <>
      {filterBar}
      <CursorModelCards
        models={models}
        pluginModels={pluginModels}
        channels={channels}
        pluginChannels={pluginChannels}
        activeTab={activeTab}
        channelFilter={channelFilter}
        searchQuery={searchQuery}
        disabled={cursorBusy}
        caReady={canAddModel}
        defaultModelId={defaultModelId}
        testingModelHashes={testingModelHashes}
        testResults={modelTestResults}
        onChannelFilterChange={setChannelFilter}
        onClearSearch={() => setSearchQuery("")}
        onAddInChannel={openNewInChannel}
        onChannelSettings={openChannelSettings}
        onTestChannel={(targets) => void testBatchModels(targets, false)}
        onCancelChannelTests={(hashes) => void cancelModelTests(hashes)}
        onTest={(model) => void testModel(model)}
        onEdit={openEdit}
        onDuplicate={(model) => void duplicateModel(model)}
        onDelete={setDeleting}
        onTestPluginModel={(model) => void testModel({ model_hash: model.id, display_name: model.displayName })}
        onPluginSettings={() => navigate("/plugins")}
        onSetDefault={(modelId) => void appStore.setDefaultModel(modelId)}
        onReorder={reorderModels}
      />
    </>
  );

  const content = (
    <div className={styles.page}>
      {takeoverBanner}
      {testTargets.length > 0 ? (
        mainPanel
      ) : (
        <CursorCaProvider>
          <CursorCaGate busy={cursorBusy} waitingForRefresh={waitingForCaRefresh} onInitialize={() => void initializeCa()} onRefresh={() => void refreshCa()}>
            <LegacyModelImport>{({ busy: importingLegacyModels, previewing, open }) =>
              <CursorModelProvider>
                <CursorModelGate busy={cursorBusy || importingLegacyModels} previewingImport={previewing} onAdd={openNew} onImport={open}>
                  {mainPanel}
                </CursorModelGate>
              </CursorModelProvider>
            }</LegacyModelImport>
          </CursorCaGate>
        </CursorCaProvider>
      )}
    </div>
  );

  const editorTestState = editing ? modelTestResults.get(editing.model_hash) : undefined;
  const editorTesting = Boolean(editing && testingModelHashes.has(editing.model_hash));

  return <>
    <PageActions position="left">
      {testTargets.length > 0 && (
        <>
          <label className={styles.searchField}>
            <Icon icon={searchIcon} size="1em" className={styles.searchIcon} />
            <input
              type="search"
              value={searchQuery}
              placeholder={t("搜索模型 / 渠道…")}
              aria-label={t("搜索模型或渠道")}
              onChange={(event) => setSearchQuery(event.target.value)}
            />
          </label>
          <button
            type="button"
            className={controls.secondary}
            disabled={cursorBusy || (!batchTesting && testingModelHashes.size > 0)}
            onClick={() => void (batchTesting ? cancelAllModelTests() : testAllModels())}
          >
            {batchTesting ? t("取消全部测试") : t("一键测试")}
          </button>
        </>
      )}
    </PageActions>
    <PageActions>
      <TooltipTrigger label={canAddModel ? t("添加模型") : t("请先初始化 CA")}>
        <button
          type="button"
          className={controls.primary}
          disabled={!canAddModel || cursorBusy}
          onClick={openNew}
        >
          <Icon icon={addIcon} size="1.05em" />
          <span>{t("添加模型")}</span>
        </button>
      </TooltipTrigger>
    </PageActions>
    <PageContent fixed title={t("Cursor 模型")} contentClassName={styles.pageContent} sections={[{ key: "cursor-settings", estimatedHeight: 640, content }]} />
    <ConfirmDialog
      open={confirmDisableTakeover}
      title={t("关闭接管Cursor？")}
      cancelLabel={t("取消")}
      confirmLabel={t("关闭接管")}
      onCancel={() => setConfirmDisableTakeover(false)}
      onConfirm={() => {
        setConfirmDisableTakeover(false);
        void appStore.setCursorEnabled(false);
      }}
    >
      <p>{t("关闭后将移除 Cursor 本地代理配置。如果你需要登陆官方账号，通常不需要关闭操作，推荐直接登陆你的账号即可(byok模型与官方账号的模型已支持无缝衔接)，是否继续关闭并清理代理？")}</p>
    </ConfirmDialog>
    <Modal fullHeight open={draft !== null} title={editing ? t("编辑模型") : t("添加模型")} banner={draft && (editorTesting || editorTestState) ? <CursorModelTestResult state={editorTestState} testing={editorTesting} /> : undefined} busy={cursorBusy || savingAndTesting} onClose={() => { if (editing && editorTesting) void cancelModelTest(editing.model_hash); setDraft(null); setEditing(null); }} onSubmit={() => void save()} submitLabel={t("保存")} secondaryAction={<button type="button" className={controls.secondary} disabled={cursorBusy || savingAndTesting} onClick={() => void (editorTesting && editing ? cancelModelTest(editing.model_hash) : saveAndTest())}>{savingAndTesting ? t("处理中…") : editorTesting ? t("取消测试") : t("保存并测试")}</button>}>
      {draft && (
        <Suspense fallback={null}>
          <CursorModelEditor
            draft={draft}
            isEditing={editing !== null}
            existingChannels={channels}
            modelOptions={modelOptions}
            discovering={discovering}
            onChange={setDraft}
            onDiscover={discover}
          />
        </Suspense>
      )}
    </Modal>
    <ConfirmDialog open={caCommand !== null} title={t("安装本地 CA")} cancelLabel={t("关闭")} confirmLabel={t("打开终端")} onCancel={() => setCaCommand(null)} onConfirm={openCaTerminal}>
      <div className={styles.editor}><strong>{t("需要授权安装证书")}</strong><span>{t("安装命令已自动复制。点击“打开终端”，将命令粘贴到终端中执行，并按提示输入密码。")}</span><pre className={styles.command}>{caCommand}</pre></div>
    </ConfirmDialog>
    <Modal open={settingsChannel !== null} title={t("渠道设置")} busy={channelSettingsBusy || cursorBusy} onClose={() => setSettingsChannel(null)} onSubmit={() => void saveChannelSettings()} submitLabel={t("保存")}>
      {settingsChannel && <div className={styles.editor}>
        <FormField label={t("渠道名称")} hint={t("应用于该渠道下的全部模型，并作为 Cursor 模型选择器中的徽章标签；清空则恢复显示服务器域名。")}>
          <TextInput placeholder={settingsChannel.domain} value={channelNameDraft} onChange={(event) => setChannelNameDraft(event.target.value)} />
        </FormField>
        <FormField label={t("服务器地址")} hint={t("修改后应用于该渠道下的全部模型；留空保持各模型现有配置不变。")}>
          <TextInput placeholder={t("留空保持不变")} value={channelBaseUrlDraft} onChange={(event) => setChannelBaseUrlDraft(event.target.value)} />
        </FormField>
        <FormField label="API Key" hint={t("修改后应用于该渠道下的全部模型；留空保持各模型现有配置不变。")}>
          <SecretTextInput placeholder={t("留空保持不变")} autoComplete="off" value={channelApiKeyDraft} onChange={(event) => setChannelApiKeyDraft(event.target.value)} />
        </FormField>
      </div>}
    </Modal>
    <ConfirmDialog open={deleting !== null} title={t("删除模型")} cancelLabel={t("取消")} confirmLabel={t("删除")} onCancel={() => setDeleting(null)} onConfirm={() => { if (deleting) void appStore.deleteModel(deleting.model_hash); setDeleting(null); }}><p>{t("确定删除这个模型吗？")}</p></ConfirmDialog>
  </>;
}

function modelInput(model: Model): ModelInput {
  const { model_hash: _hash, created_at_ms: _created, updated_at_ms: _updated, ...input } = model;
  return input;
}

function sharedValue(values: string[]): string | null {
  const [first, ...rest] = values;
  if (first === undefined) return null;
  return rest.every((value) => value === first) ? first : null;
}

function draftInput(draft: CursorModelDraft): ModelInput {
  const model = {
    ...draft.model,
    group_name: draft.model.group_name?.trim() || null,
    display_name: draft.model.display_name.trim(),
    base_url: draft.model.base_url.trim(),
    api_key: draft.model.api_key.trim(),
    tooltip_data: draft.model.tooltip_data.trim(),
    model_id: draft.model.model_id.trim(),
    openai_extra_params: parseObject(draft.openAIExtraParamsText, t("OpenAI 额外参数")),
    custom_headers: parseHeaders(draft.customHeadersText),
    anthropic_extra_params: parseObject(draft.anthropicExtraParamsText, t("Anthropic 额外参数")),
  };
  if (!model.group_name || !model.display_name || !model.base_url || !model.api_key || !model.tooltip_data || !model.model_id) throw new Error(t("渠道名称、服务器地址或完整请求 URL、API Key、模型名称、显示名称和备注不能为空"));
  for (const [label, value] of [[t("上下文窗口 Token"), model.context_window_tokens], [t("最大输出 Token"), model.type === "openai" ? model.max_completion_tokens : model.anthropic_max_tokens], [t("思考预算 Token"), model.thinking_budget_tokens]] as const) {
    if (value !== null && (!Number.isSafeInteger(value) || value <= 0)) throw new Error(t("{label} 必须是大于 0 的整数", { label }));
  }
  return model;
}

function parseHeaders(text: string): Record<string, string> {
  const parsed = parseObject(text, t("自定义 Headers"));
  if (Object.values(parsed).some((value) => typeof value !== "string")) throw new Error(t("自定义 Headers 的值必须都是字符串"));
  return parsed as Record<string, string>;
}

function parseObject(text: string, label: string): Record<string, unknown> {
  let parsed: unknown;
  try { parsed = JSON.parse(text || "{}"); } catch { throw new Error(t("{label} 必须是有效 JSON", { label })); }
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") throw new Error(t("{label} 必须是 JSON 对象", { label }));
  return parsed as Record<string, unknown>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
