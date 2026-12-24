import type { CallQuery, CallScope, CaTrustInstallOutcome, ChannelDraft, ModelPricing, ModelRow, ModelTestReceipt, Snapshot } from "./GatewayTypes";
import { cleanup, effect, Image, resource, signal, Text, token, View } from "nsh";
import { Button, Tab, Tabs, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import refreshIcon from "../../assets/mdi/refresh.svg";
import { bindCallExportToast, createCallExport } from "../screens/CallExport";
import type { MetricKey } from "../screens/CallMetric";
import { CallFilters, Calls, type CallStatus, createCallView } from "../screens/Calls";
import { isModelActive } from "../screens/ChannelAccess";
import type { SaveChannel } from "../screens/ChannelForm";
import type { LimitsActions } from "../screens/ModelLimitsForm";
import { createModelFilters, createModelView, ModelActions, Models, type ModelTesting, type ModelTestOutcome } from "../screens/Models";
import { ModelTestDetails } from "../screens/ModelTestDetails";
import { Overview } from "../screens/Overview";
import { type DatedScope, type RangeFilter, RangeSelector } from "../screens/Range";
import type { RemoteSshActions, RemoteSshBusy } from "../screens/RemoteSsh";
import { Settings, type SettingsTab, theme } from "../screens/Settings";
import { credentialIssue, type CredentialIssue } from "../ui/GatewayError";
import { createToastController, DEFAULT_TOAST_TIMEOUT, ToastContext, ToastViewport } from "../ui/Toast";
import type { DesktopGateway } from "./Application";
import { StatusBar } from "./StatusBar";
import { createUpdater, UpdateDialog, type UpdaterDriver } from "./Updater";

const pages = [
  { id: "overview", title: () => t("nav.overview") },
  { id: "calls", title: () => t("nav.calls") },
  { id: "models", title: () => t("nav.models") },
  { id: "settings", title: () => t("nav.settings") },
] as const;

type Page = (typeof pages)[number];

function Header(props: {
  current: Page;
  select: (page: Page) => void;
}) {
  return (
    <View testID="desktop-header" desktop={{ windowDrag: true }} class="h-[52px] shrink-0 items-center justify-center border-b border-border bg-chrome">
      <Tabs
        orientation="horizontal"
        desktop={{ windowDrag: false }}
        class="flex-row gap-0.5 rounded-[9px] border border-foreground/[0.07] bg-capsule p-0.5"
        indicatorClass="inset-y-0.5 rounded-[7px] border border-foreground/[0.10] bg-selected shadow-sm"
      >
        <Each of={pages}>
          {page => {
            const active = () => props.current === page();
            return (
              <Tab
                testID={`nav-${page().id}`}
                selected={active()}
                accessibilityLabel={page().title()}
                onPress={() => props.select(page())}
                class={`group h-7 items-center justify-center rounded-[7px] bg-transparent px-3 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary ${
                  active()
                    ? "cursor-default"
                    : "cursor-pointer hover:bg-foreground/[0.06] active:bg-foreground/[0.10]"
                }`}
              >
                <Text class="text-xs font-medium text-muted-foreground transition-colors duration-150 group-hover:text-foreground group-selected:text-foreground">
                  {page().title()}
                </Text>
              </Tab>
            );
          }}
        </Each>
      </Tabs>
    </View>
  );
}

let overviewSequence = 0;
const TEST_CONCURRENCY = 6;

export function createDesktopState(
  gateway: DesktopGateway,
  visible: () => boolean,
  updaterDriver?: UpdaterDriver,
) {
  const toast = createToastController(visible);
  const updater = createUpdater(toast, updaterDriver);
  const startup = resource(() => gateway.start());
  const subscribed = signal(false);
  const refreshTick = signal(0);
  const cursorAppState = signal("unknown");
  const callView = createCallView();
  const modelFilters = createModelFilters();
  const exporting = createCallExport(gateway);
  bindCallExportToast(exporting, toast);
  const range = signal<RangeFilter>({ preset: "month" });
  const dirty = signal(false);
  const snapshot = resource<boolean, Snapshot>(subscribed, () => gateway.snapshot());
  const activeTests = signal<ReadonlyMap<string, { stopping: boolean }>>(new Map());
  const batchRunning = signal(false);
  const batchChannelId = signal<string | null>(null);
  const batchStopping = signal(false);
  const testProgress = signal({ done: 0, total: 0 });
  const testResults = signal<ReadonlyMap<string, ModelTestOutcome>>(new Map());
  const testRunning = () => activeTests().size > 0 || batchRunning();
  const writing = signal(false);
  const caInstalling = signal(false);
  const busy = () => writing() || testRunning();
  const writeError = signal<CredentialIssue | "nav.error">();
  const disableFailed = signal(false);
  const confirmingDisable = signal(false);
  const caRequired = signal(0);
  let rejectedCaSnapshot: Snapshot | undefined;
  let batchCancelled = false;
  let singleNeedsRefresh = false;
  let stopInFlight: Promise<void> | undefined;
  const cancelledIds = new Set<string>();
  const loading = () => startup.loading() || snapshot.loading();
  const loadFailed = () => startup.state() === "errored" || snapshot.state() === "errored";
  const gatewayError = () => loadFailed()
    ? credentialIssue(startup.error() ?? snapshot.error()) ?? (snapshot() ? "nav.error" : "nav.databaseError")
    : writeError();
  const blocked = () => !subscribed() || busy() || loading() || loadFailed();
  const cursorBusy = () => snapshot()?.cursorEnabled ? writing() || confirmingDisable() : blocked();
  let active = true;
  cleanup(() => {
    active = false;
    if (testRunning()) {
      batchCancelled = true;
      for (const id of activeTests().keys()) cancelledIds.add(id);
      void gateway.cancelTest().catch(() => {});
    }
  });

  function invalidate() {
    if (active && subscribed()) dirty.set(true);
  }

  effect(() => {
    void gateway.setAppearance?.(theme.current())?.catch(() => {});
  });

  const callAttempts = (id: string) => gateway.callAttempts(id);
  const callPage = (query: CallQuery) => gateway.callPage(query);
  const diagnoseTakeover = gateway.diagnoseTakeover ? () => gateway.diagnoseTakeover!() : undefined;
  const remoteSshBusy = signal<RemoteSshBusy | null>(null);
  async function mutateRemoteSsh<Result>(
    alias: string,
    action: RemoteSshBusy["action"],
    operation: () => Promise<Result>,
  ): Promise<Result | undefined> {
    if (!active || remoteSshBusy()) return undefined;
    remoteSshBusy.set({ alias, action });
    try {
      return await operation();
    } finally {
      if (active) remoteSshBusy.set(null);
    }
  }
  const remoteSsh: RemoteSshActions = {
    busy: () => remoteSshBusy(),
    list: () => gateway.remoteSshHosts(),
    configure: alias => mutateRemoteSsh(alias, "configuring", () => gateway.configureRemoteSsh(alias)),
    remove: alias => mutateRemoteSsh(alias, "removing", () => gateway.removeRemoteSsh(alias)),
  };

  effect(() => {
    if (!visible() || startup.state() !== "ready") return;
    let listening = true;
    const stop = gateway.onChange(invalidate, state => {
      if (listening) cursorAppState.set(state);
    });
    subscribed.set(true);
    return () => {
      listening = false;
      cursorAppState.set("unknown");
      subscribed.set(false);
      dirty.set(false);
      stop();
    };
  });

  effect(() => {
    if (!visible() && batchRunning()) void stopAllTests();
  });

  effect(() => {
    if (!dirty() || !subscribed() || writing() || testRunning() || snapshot.loading()) return;
    dirty.set(false);
    snapshot.refetch();
  });

  effect(() => {
    if (confirmingDisable() && subscribed() && !snapshot.loading()) confirmingDisable.set(false);
  });

  effect(() => {
    const data = snapshot();
    if (data && data !== rejectedCaSnapshot) rejectedCaSnapshot = undefined;
    if (caRequired() > 0 && !dirty() && !snapshot.loading() && data && data !== rejectedCaSnapshot && data.cursorProxy.caState === "ready") {
      caRequired.set(0);
    }
  });

  function refresh() {
    if (!active || !visible() || writing() || testRunning() || loading()) return;
    writeError.set(undefined);
    refreshTick.update(count => count + 1);
    if (startup.state() === "errored") startup.refetch();
    else invalidate();
  }

  async function run(operation: () => Promise<void>, { blocked = busy(), handlesError, rethrow = false }: {
    blocked?: boolean;
    handlesError?: (issue?: CredentialIssue, error?: unknown) => boolean;
    rethrow?: boolean;
  } = {}) {
    if (!active || !subscribed() || blocked) return false;
    writing.set(true);
    writeError.set(undefined);
    try {
      await operation();
      if (active && subscribed()) {
        dirty.set(false);
        snapshot.refetch();
      }
      return true;
    } catch (error) {
      const issue = credentialIssue(error);
      if (active && !handlesError?.(issue, error)) writeError.set(issue ?? "nav.error");
      if (rethrow) throw error;
      return false;
    } finally {
      if (active) writing.set(false);
    }
  }

  const channelApiKeys = (id: string) => gateway.channelApiKeys(id);

  async function discoverChannel(draft: ChannelDraft) {
    try {
      return await gateway.discoverChannel(draft);
    } catch (error) {
      if (draft.id) invalidate();
      throw error;
    }
  }

  function channelModelIds(channelId: string) {
    const ids = new Set<string>();
    const data = snapshot();
    if (!data) return ids;
    for (const model of data.models) {
      if (model.channelId === channelId) ids.add(model.id);
    }
    const existing = data.channels.find(channel => channel.id === channelId);
    for (const model of existing?.models ?? []) ids.add(model.id);
    return ids;
  }

  const saveChannel: SaveChannel = async (draft, models, declaredContexts, handlesError) => {
    const affectedIds = draft.id ? channelModelIds(draft.id) : undefined;
    const saved = await run(() => gateway.saveChannel(draft, models, declaredContexts), {
      handlesError: issue => {
        if (draft.id) invalidate();
        return handlesError(issue);
      },
    });
    if (active && saved) {
      if (draft.id && affectedIds) {
        for (const id of channelModelIds(draft.id)) affectedIds.add(id);
        if (affectedIds.size > 0) {
          testResults.update(previous => {
            let changed = false;
            const next = new Map(previous);
            for (const id of affectedIds) {
              if (next.delete(id)) changed = true;
            }
            return changed ? next : previous;
          });
        }
      }
      if (snapshot()?.cursorEnabled) {
        toast.show({
          id: "channel-saved",
          testID: "channel-saved-toast",
          tone: "success",
          message: () => t("channels.savedCursorRefresh"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
      }
    }
    return saved;
  };
  async function deleteChannel(id: string, revision: string) {
    const affectedIds = channelModelIds(id);
    const deleted = await run(() => gateway.deleteChannel(id, revision), {
      blocked: blocked(),
      handlesError: (issue, error) => {
        invalidate();
        const reason = error instanceof Error ? error.message : String(error ?? "");
        toast.show({
          id: "channel-delete-error",
          testID: "channel-delete-error",
          tone: "error",
          message: () => issue ? t(issue) : reason === "channel stale" ? t("channels.stale") : t("channels.deleteFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
        return true;
      },
    });
    if (active && deleted) {
      if (affectedIds.size > 0) {
        testResults.update(previous => {
          let changed = false;
          const next = new Map(previous);
          for (const modelId of affectedIds) {
            if (next.delete(modelId)) changed = true;
          }
          return changed ? next : previous;
        });
      }
      toast.show({
        id: "channel-deleted",
        testID: "channel-deleted-toast",
        tone: "success",
        message: () => t("channels.deleted"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    }
    return deleted;
  }
  async function deleteModel(id: string, revision?: string) {
    const deleted = await run(() => gateway.deleteModel(id, revision ?? null), {
      blocked: blocked(),
      handlesError: (issue, error) => {
        invalidate();
        const reason = error instanceof Error ? error.message : String(error ?? "");
        toast.show({
          id: "model-delete-error",
          testID: "model-delete-error",
          tone: "error",
          message: () => issue ? t(issue) : reason === "channel stale" ? t("channels.stale") : t("models.deleteFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
        return true;
      },
    });
    if (active && deleted) {
      clearTestOutcome(id);
      toast.show({
        id: "model-deleted",
        testID: "model-deleted-toast",
        tone: "success",
        message: () => t("models.deleted"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    }
    return deleted;
  }
  async function setChannelEnabled(id: string, revision: string, enabled: boolean) {
    return run(async () => {
      toast.clear("channel-toggle-error");
      await gateway.setChannelEnabled(id, revision, enabled);
    }, {
      blocked: blocked() || dirty(),
      handlesError: (issue, error) => {
        invalidate();
        const reason = error instanceof Error ? error.message : String(error ?? "");
        toast.show({
          id: "channel-toggle-error",
          testID: "channel-toggle-error",
          tone: "error",
          message: () => issue ? t(issue) : reason === "channel stale" ? t("channels.toggleStale") : t("channels.toggleFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
        return true;
      },
    });
  }
  async function setModelEnabled(id: string, revision: string | undefined, enabled: boolean) {
    return run(async () => {
      toast.clear("model-toggle-error");
      await gateway.setModelEnabled(id, revision ?? null, enabled);
    }, {
      blocked: blocked() || dirty(),
      handlesError: (issue, error) => {
        invalidate();
        const reason = error instanceof Error ? error.message : String(error ?? "");
        toast.show({
          id: "model-toggle-error",
          testID: "model-toggle-error",
          tone: "error",
          message: () => issue ? t(issue) : reason === "channel stale" ? t("channels.toggleStale") : t("models.toggleFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
        return true;
      },
    });
  }
  const pricing = {
    load: (id: string) => gateway.modelPricing(id),
    save: (id: string, value: ModelPricing, dialogOpen: () => boolean) =>
      run(() => gateway.setModelPricing(id, value), { blocked: blocked() || dirty(), handlesError: dialogOpen }),
  };
  const limits: LimitsActions = {
    load: (id, version) => gateway.modelLimits(id, version),
    save: async (id, version, value, dialogOpen) => {
      const saved = await run(() => gateway.setModelLimits(id, version, value), {
        blocked: blocked() || dirty(), rethrow: true,
        handlesError: () => {
          invalidate();
          return dialogOpen();
        },
      });
      if (active && saved) clearTestOutcome(id);
      return saved;
    },
  };
  async function installCaTrust(): Promise<CaTrustInstallOutcome> {
    if (!active || !subscribed() || blocked()) return "failed";
    caInstalling.set(true);
    writing.set(true);
    writeError.set(undefined);
    try {
      const outcome = await gateway.installCaTrust();
      if (active && subscribed()) {
        dirty.set(false);
        snapshot.refetch();
      }
      return outcome;
    } catch {
      if (active && subscribed()) {
        dirty.set(false);
        snapshot.refetch();
      }
      return "failed";
    } finally {
      if (active) {
        caInstalling.set(false);
        writing.set(false);
      }
    }
  }
  const setDefault = (id: string) => run(() => gateway.setDefault(id), { blocked: blocked() });
  const setDefaultContextWindow = (preset: string) => {
    void run(() => gateway.setDefaultContextWindow(preset), {
      blocked: blocked(),
      handlesError: () => {
        invalidate();
        return false;
      },
    });
  };

  async function saveCursorEnabled(enabled: boolean): Promise<"saved" | "ca_required" | "failed"> {
    if (!active || !subscribed() || cursorBusy()) return "failed";
    const before = snapshot();
    let caTrustRequired = false;
    const saved = await run(() => gateway.setCursorEnabled(enabled), {
      blocked: false,
      handlesError: (_, error) => {
        invalidate();
        if (enabled && (error instanceof Error ? error.message : error) === "ca trust required") {
          caTrustRequired = true;
          rejectedCaSnapshot = before;
          return true;
        }
        return !enabled;
      },
    });
    if (!active) return "failed";
    if (caTrustRequired) {
      caRequired.update(count => count + 1);
      return "ca_required";
    }
    if (saved || !enabled) disableFailed.set(!saved);
    if (saved && !enabled) confirmingDisable.set(true);
    return saved ? "saved" : "failed";
  }

  function setCursorEnabled(enabled: boolean) {
    const current = snapshot();
    if (!current || current.cursorEnabled === enabled) return Promise.resolve<"saved" | "ca_required" | "failed">("failed");
    return saveCursorEnabled(enabled);
  }

  function retryDisable() {
    if (disableFailed()) void saveCursorEnabled(false);
  }

  function firstUse() {
    const data = snapshot();
    return !!data && data.callCount === 0 && data.traceCount === 0;
  }

  function setTestOutcome(id: string, outcome: ModelTestOutcome) {
    testResults.update(previous => {
      const next = new Map(previous);
      next.set(id, outcome);
      return next;
    });
  }

  function clearTestOutcome(id: string) {
    if (!testResults().has(id)) return;
    testResults.update(previous => {
      const next = new Map(previous);
      next.delete(id);
      return next;
    });
  }

  function desktopErrorMessage() {
    const messages = [];
    const problem = gatewayError();
    if (problem) messages.push(t(problem));
    if (disableFailed()) messages.push(t("settings.disableUnsaved"));
    return messages.join(" ");
  }

  effect(() => {
    const problem = gatewayError();
    const retryable = disableFailed();
    const persistent = loadFailed() || retryable;
    if (!problem && !retryable) {
      toast.clear("desktop-error");
      return;
    }
    toast.show({
      id: "desktop-error",
      testID: "desktop-error",
      tone: "error",
      message: desktopErrorMessage,
      timeout: persistent ? null : DEFAULT_TOAST_TIMEOUT,
      action: retryable ? {
        testID: "cursor-retry-disable",
        label: () => t("settings.retryDisable"),
        accessibilityLabel: () => t("settings.retryDisable"),
        disabled: cursorBusy,
        onPress: retryDisable,
      } : undefined,
      onDismiss: () => {
        if (!loadFailed() && !disableFailed()) writeError.set(undefined);
      },
    });
  });

  function dismissWriteError(issue: CredentialIssue) {
    if (writeError() === issue) writeError.set(undefined);
  }

  function setActiveTest(id: string, state: { stopping: boolean } | null) {
    activeTests.update(previous => {
      const next = new Map(previous);
      if (state) next.set(id, state);
      else next.delete(id);
      return next;
    });
  }

  function validTestTarget(model: ModelRow) {
    const data = snapshot();
    if (!data || !model.testVersion || !model.origin) return false;
    if (!data.models.some(row => row.id === model.id && row.testVersion === model.testVersion)) return false;
    const channel = data.channels.find(item => item.id === model.channelId);
    return !channel || channel.hasEnabledGrant;
  }

  async function executeModelTest(model: ModelRow, batch: boolean): Promise<ModelTestOutcome["status"]> {
    cancelledIds.delete(model.id);
    setActiveTest(model.id, { stopping: false });
    setTestOutcome(model.id, { status: "testing", testVersion: model.testVersion });
    let status: ModelTestOutcome["status"] = "failed";
    try {
      const receipt = await gateway.testModel(model);
      if (!active) return "cancelled";
      status = receipt.status === "ok" || receipt.status === "cancelled" ? receipt.status : "failed";
      const issue = credentialIssue(receipt.issue);
      if (status === "failed" && issue) writeError.set(issue);
      const hasReceipt = !!(receipt.callId.trim() || receipt.detail?.trim() || receipt.issue?.trim());
      setTestOutcome(model.id, {
        status,
        testVersion: model.testVersion,
        durationMs: receipt.metrics?.durationMs,
        detail: receipt.detail?.trim() || undefined,
        receipt: hasReceipt ? receipt : undefined,
        issue,
      });
    } catch (error) {
      if (!active) return "cancelled";
      status = cancelledIds.has(model.id) ? "cancelled" : "failed";
      const issue = credentialIssue(error);
      if (status === "failed" && issue) writeError.set(issue);
      setTestOutcome(model.id, {
        status,
        testVersion: model.testVersion,
        issue,
      });
    } finally {
      cancelledIds.delete(model.id);
      if (!batch && status === "failed") singleNeedsRefresh = true;
      if (active) {
        setActiveTest(model.id, null);
        if (!batch && activeTests().size === 0 && singleNeedsRefresh) {
          singleNeedsRefresh = false;
          if (!dirty()) invalidate();
        }
      }
    }
    return status;
  }

  function canTestModel(id: string) {
    return active && subscribed() && !writing() && !loading() && !loadFailed()
      && !batchRunning() && !activeTests().has(id);
  }

  function startSingleTest(model: ModelRow) {
    if (!canTestModel(model.id)) return;
    if (dirty() && activeTests().size === 0) return;
    if (!validTestTarget(model)) return;
    writeError.set(undefined);
    void executeModelTest(model, false);
  }

  async function startBatchTests(models: ModelRow[], channelId?: string) {
    if (!active || blocked() || dirty()) return;
    const targets = models.filter(validTestTarget);
    if (targets.length === 0) return;
    writeError.set(undefined);
    batchCancelled = false;
    batchRunning.set(true);
    batchChannelId.set(channelId ?? null);
    batchStopping.set(false);
    testProgress.set({ done: 0, total: targets.length });
    testResults.update(previous => {
      const next = new Map(previous);
      for (const model of targets) {
        next.set(model.id, { status: "queued", testVersion: model.testVersion });
      }
      return next;
    });
    let cursor = 0;
    let done = 0;
    let total = targets.length;
    async function worker() {
      while (active) {
        while (stopInFlight) await stopInFlight;
        if (!active) return;
        const index = cursor++;
        if (index >= targets.length) return;
        const model = targets[index];
        if (batchCancelled) {
          setTestOutcome(model.id, { status: "cancelled", testVersion: model.testVersion });
          continue;
        }
        const status = await executeModelTest(model, true);
        if (!active) return;
        while (stopInFlight) await stopInFlight;
        if (!active) return;
        if (status !== "cancelled") {
          done++;
          testProgress.set({ done, total });
        } else if (!batchCancelled) {
          total = Math.max(done, total - 1);
          testProgress.set({ done, total });
        }
      }
    }
    try {
      const concurrency = Math.min(TEST_CONCURRENCY, targets.length);
      await Promise.all(Array.from({ length: concurrency }, worker));
    } finally {
      if (active) {
        batchRunning.set(false);
        batchChannelId.set(null);
        batchStopping.set(false);
        invalidate();
      }
    }
  }

  async function stopOneTest(id: string) {
    const current = activeTests().get(id);
    if (!active || !current || current.stopping) return;
    cancelledIds.add(id);
    setActiveTest(id, { stopping: true });
    try {
      await gateway.cancelTest(id);
    } catch {
      if (active && activeTests().get(id)?.stopping) {
        cancelledIds.delete(id);
        setActiveTest(id, { stopping: false });
        writeError.set("nav.error");
      }
    }
  }

  async function stopAllTests() {
    if (!active || !testRunning() || batchStopping()) return;
    batchStopping.set(true);
    const markedIds: string[] = [];
    activeTests.update(previous => {
      const next = new Map(previous);
      for (const [id, state] of next) {
        if (!state.stopping) {
          markedIds.push(id);
          cancelledIds.add(id);
          next.set(id, { stopping: true });
        }
      }
      return next;
    });
    let releaseStop!: () => void;
    const gate = new Promise<void>(resolve => { releaseStop = resolve; });
    stopInFlight = gate;
    try {
      await gateway.cancelTest();
      if (!active) return;
      batchCancelled = true;
      testResults.update(previous => {
        let changed = false;
        const next = new Map(previous);
        for (const [id, outcome] of next) {
          if (outcome.status === "queued") {
            next.set(id, { status: "cancelled", testVersion: outcome.testVersion });
            changed = true;
          }
        }
        return changed ? next : previous;
      });
      if (!batchRunning()) batchStopping.set(false);
    } catch {
      if (active && batchStopping()) {
        batchStopping.set(false);
        activeTests.update(previous => {
          const next = new Map(previous);
          for (const id of markedIds) {
            if (next.get(id)?.stopping) {
              cancelledIds.delete(id);
              next.set(id, { stopping: false });
            }
          }
          return next;
        });
        writeError.set("nav.error");
      }
    } finally {
      if (stopInFlight === gate) stopInFlight = undefined;
      releaseStop();
    }
  }

  const testing: ModelTesting = {
    firstUse,
    blocked,
    batchRunning,
    batchChannelId,
    isRunning: id => activeTests().has(id),
    isStopping: id => activeTests().get(id)?.stopping ?? false,
    canTest: canTestModel,
    stopping: batchStopping,
    progress: testProgress,
    results: testResults,
    startSingle: startSingleTest,
    startBatch: (models, channelId) => { void startBatchTests(models, channelId); },
    stopOne: id => { void stopOneTest(id); },
    stop: () => { void stopAllTests(); },
  };
  async function overview(start: number, end: number, models: string[], signal: AbortSignal) {
    signal.throwIfAborted();
    const requestId = String(++overviewSequence);
    const cancel = () => { void gateway.cancelOverview(requestId).catch(() => {}); };
    signal.addEventListener("abort", cancel, { once: true });
    try {
      return await gateway.overview(start, end, models, requestId);
    } finally {
      signal.removeEventListener("abort", cancel);
    }
  }

  return {
    toast, updater, visible, snapshot, overview, range, callPage, callAttempts, callView, modelFilters, exporting,
    remoteSsh, advanced: gateway.advanced, diagnoseTakeover, invalidate, refreshTick,
    writing, testRunning, cursorBusy, cursorAppState, loading, loadFailed, refresh, dismissWriteError,
    channelApiKeys, discoverChannel, saveChannel, deleteChannel, deleteModel, setChannelEnabled, setModelEnabled, pricing, limits, installCaTrust, caInstalling, caRequired,
    setDefault, setDefaultContextWindow, setCursorEnabled, testing,
  };
}

export function Desktop(props: { state: ReturnType<typeof createDesktopState> }) {
  const {
    toast, snapshot, writing, testRunning, loading, loadFailed, refresh, dismissWriteError,
    channelApiKeys, discoverChannel, saveChannel, deleteChannel, deleteModel, setChannelEnabled, setModelEnabled, setDefault, setDefaultContextWindow,
    setCursorEnabled, testing, range, callView, cursorBusy, caRequired, installCaTrust, caInstalling,
  } = props.state;
  const page = signal<Page>(pages[0]);
  const settingsTab = signal<SettingsTab>("general");
  const displayedRange = signal<DatedScope>();
  const modelView = createModelView(props.state.modelFilters);
  function showCalls(status: CallStatus, scope: CallScope, filters?: { source?: string; metric?: MetricKey }) {
    callView.reset(status, scope, filters ?? {});
    page.set(pages[1]);
  }
  const testDetails = signal<ModelTestReceipt>();
  effect(() => {
    const receipt = testDetails();
    if (receipt?.status === "failed") {
      const issue = credentialIssue(receipt.issue);
      if (issue) dismissWriteError(issue);
    }
  });
  function showTestCall(id: string) {
    testDetails.set(undefined);
    callView.reset("all", null, { source: "model_test", searchMode: "call_id", search: id });
    page.set(pages[1]);
  }
  const showModels = () => page.set(pages[2]);
  const showSettings = (tab?: SettingsTab) => {
    if (tab) settingsTab.set(tab);
    page.set(pages[3]);
  };
  let mounted = true;
  cleanup(() => { mounted = false; });
  function toggleCursor(enabled: boolean) {
    const current = snapshot();
    if (!current || current.cursorEnabled === enabled) return;
    if (enabled && current.cursorProxy.caState !== "ready") {
      caRequired.update(count => count + 1);
      showSettings("proxy");
      return;
    }
    void setCursorEnabled(enabled).then(outcome => {
      if (mounted && outcome === "ca_required") showSettings("proxy");
    });
  }
  const refreshLabel = () => loadFailed() ? t("nav.retry") : t("nav.refresh");

  return (
    <ToastContext.Provider value={toast}>
      <View class="min-h-0 flex-1 bg-background">
        <Header current={page()} select={page.set} />
        <View role="tabpanel" accessibilityLabel={page().title()} class="min-h-0 w-full max-w-[1420px] flex-1 self-center gap-3.5 px-5 py-3.5">
          <View class="h-9 shrink-0 flex-row items-center gap-1.5">
            <Text role="header" testID="page-title" class="min-w-0 flex-1 truncate text-[18px] font-semibold text-foreground">{page().title()}</Text>
            <If when={page().id === "overview" ? snapshot() : undefined}>
              {data => (
                <>
                  <If when={!data().models.some(row => isModelActive(row, data().channels))}>
                    <Button testID="overview-add-model" onPress={showModels} class="h-7 justify-center rounded-lg px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                      <Text class="text-xs font-medium text-primary">{t("nav.models")}</Text>
                    </Button>
                  </If>
                  <RangeSelector filter={range()} displayed={displayedRange()} select={range.set} models={data().models} />
                </>
              )}
            </If>
            <If when={page().id === "calls" && !!snapshot()}>
              <CallFilters view={callView} />
            </If>
            <If when={page().id === "models" ? snapshot() : undefined}>
              {data => <ModelActions view={modelView} models={data().models} channels={data().channels} testing={testing} empty={data().models.length === 0 && data().channels.length === 0} />}
            </If>
            <Button
              testID="refresh"
              accessibilityLabel={refreshLabel()}
              tooltip={<Tooltip class="rounded-md bg-foreground px-2 py-1"><Text class="text-xs text-background">{refreshLabel()}</Text></Tooltip>}
              onPress={refresh}
              disabled={loading() || writing() || testRunning()}
              class="size-8 cursor-pointer items-center justify-center rounded-lg hover:bg-capsule active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Image src={refreshIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
            </Button>
          </View>
          <If when={page().id === "settings" && !!snapshot()} else={
            <If when={snapshot()} else={
              <If when={loading()}>
                <View class="flex-1 items-center justify-center">
                  <Text class="text-sm text-muted-foreground">{t("nav.loading")}</Text>
                </View>
              </If>
            }>
              {data => (
                <View class="min-h-0 flex-1">
                  <If when={page().id === "overview"}>
                    <Overview active={props.state.visible()} snapshot={data} range={range()} query={props.state.overview} onCalls={showCalls}
                      onScope={displayedRange.set} />
                  </If>
                  <If when={page().id === "models"}>
                    <Models view={modelView} channels={data().channels} models={data().models} defaultContextWindow={data().defaultContextWindow}
                      testing={testing} pricing={props.state.pricing} limits={props.state.limits}
                      onTestDetails={testDetails.set}
                      channelApiKeys={channelApiKeys} discoverChannel={discoverChannel} saveChannel={saveChannel}
                      deleteChannel={deleteChannel} deleteModel={deleteModel}
                      setChannelEnabled={setChannelEnabled} setModelEnabled={setModelEnabled} setDefault={setDefault} />
                  </If>
                  <If when={page().id === "calls" && props.state.visible()}>
                    <Calls snapshot={data} query={props.state.callPage} queryAttempts={props.state.callAttempts} exporting={props.state.exporting} view={callView} />
                  </If>
                </View>
              )}
            </If>
          }>
            <Settings tab={settingsTab()} selectTab={settingsTab.set} snapshot={snapshot} blocked={testing.blocked()}
              remoteSsh={props.state.remoteSsh}
              setDefaultContextWindow={setDefaultContextWindow}
              caRequired={caRequired()} onCaAlertShown={() => caRequired.set(0)}
              installCaTrust={installCaTrust} caInstalling={caInstalling()} onRecheckCa={refresh}
              updater={props.state.updater}
              diagnoseTakeover={props.state.diagnoseTakeover}
              advanced={props.state.advanced} refreshTick={props.state.refreshTick()} onAdvancedMutated={props.state.invalidate} />
          </If>
        </View>
        <StatusBar
          snapshot={snapshot()}
          cursorAppState={props.state.cursorAppState()}
          busy={cursorBusy()}
          setCursorEnabled={toggleCursor}
          onModels={showModels}
          onSettings={() => showSettings("proxy")}
          updater={props.state.updater}
        />
        <If when={testDetails()}>
          {receipt => <ModelTestDetails receipt={receipt()} query={props.state.callAttempts} onHistory={showTestCall} close={() => testDetails.set(undefined)} />}
        </If>
        <UpdateDialog updater={props.state.updater} />
        <ToastViewport />
      </View>
    </ToastContext.Provider>
  );
}
