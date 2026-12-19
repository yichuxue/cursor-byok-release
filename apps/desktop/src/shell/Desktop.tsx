import type { CallQuery, CallScope, ChannelDraft, ModelPricing, ModelRow, ModelTestReceipt, Snapshot } from "cursor-byok/native";
import { cleanup, effect, Image, resource, signal, Text, token, View } from "nsh";
import { Button, Tab, Tabs, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import refreshIcon from "../../assets/mdi/refresh.svg";
import { createCallExport } from "../screens/CallExport";
import type { MetricKey } from "../screens/CallMetric";
import { CallFilters, Calls, type CallStatus, createCallView } from "../screens/Calls";
import { modelSetup } from "../screens/ChannelAccess";
import type { SaveChannel } from "../screens/ChannelForm";
import type { CommitActions } from "../screens/CommitSettings";
import { createDiagnostics } from "../screens/Diagnostics";
import type { ExternalApiActions, ExternalApiChange } from "../screens/ExternalApi";
import type { GlobalPricingActions } from "../screens/GlobalPricing";
import type { LimitsActions } from "../screens/ModelLimitsForm";
import { createModelFilters, createModelView, ModelActions, Models } from "../screens/Models";
import { type ModelTestKind, type ModelTestState, type ModelTesting, nextStep } from "../screens/ModelTest";
import { ModelTestDetails } from "../screens/ModelTestDetails";
import { Overview } from "../screens/Overview";
import { type DatedScope, type RangeFilter, RangeSelector } from "../screens/Range";
import type { RecordingActions } from "../screens/Recording";
import { Settings } from "../screens/Settings";
import { createStoragePreview } from "../screens/Storage";
import { credentialIssue, type CredentialIssue } from "../ui/GatewayError";
import type { DesktopGateway } from "./Application";
import { StatusBar } from "./StatusBar";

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
    <View testID="desktop-header" desktop={{ windowDrag: true }} class="h-11 shrink-0 items-center justify-center border-b border-border bg-chrome">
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

export function createDesktopState(
  gateway: DesktopGateway,
  visible: () => boolean,
) {
  const startup = resource(() => gateway.start());
  const subscribed = signal(false);
  const cursorAppState = signal("unknown");
  const callView = createCallView();
  const modelFilters = createModelFilters();
  const exporting = createCallExport(gateway);
  const diagnostics = createDiagnostics(gateway);
  const storage = createStoragePreview(gateway);
  const range = signal<RangeFilter>({ preset: "month" });
  const dirty = signal(false);
  const snapshot = resource<boolean, Snapshot>(subscribed, () => gateway.snapshot());
  const test = signal<ModelTestState>();
  const cancelling = signal(false);
  const writing = signal(false);
  const busy = () => writing() || cancelling() || test()?.status === "testing" || test()?.status === "stopping";
  const writeError = signal<CredentialIssue | "nav.error">();
  const disableFailed = signal(false);
  const confirmingDisable = signal(false);
  const caRequired = signal(0);
  let rejectedCaSnapshot: Snapshot | undefined;
  const loading = () => startup.loading() || snapshot.loading();
  const loadFailed = () => startup.state() === "errored" || snapshot.state() === "errored";
  const gatewayError = () => loadFailed()
    ? credentialIssue(startup.error() ?? snapshot.error()) ?? (snapshot() ? "nav.error" : "nav.databaseError")
    : writeError();
  const blocked = () => !subscribed() || busy() || loading() || loadFailed();
  const cursorBusy = () => snapshot()?.cursorEnabled ? writing() || confirmingDisable() : blocked();
  let active = true;
  cleanup(() => { active = false; });

  function invalidate() {
    if (active && subscribed()) dirty.set(true);
  }

  const changingApi = signal<ExternalApiChange>();
  const externalUnavailable = () => !active || !visible() || !subscribed() || startup.state() !== "ready"
    || snapshot.state() !== "ready" || dirty() || !!changingApi();
  const externalBlocked = () => externalUnavailable() || busy();
  const externalStopBlocked = () => externalUnavailable() || writing();
  async function changeExternalApi(change: ExternalApiChange, blocked: boolean, operation: () => Promise<boolean>) {
    if (blocked) return false;
    changingApi.set(change);
    try {
      return await operation();
    } finally {
      if (active) {
        invalidate();
        changingApi.set(undefined);
      }
    }
  }
  const externalApi: ExternalApiActions = {
    pending: changingApi,
    blocked: externalBlocked,
    stopBlocked: externalStopBlocked,
    configure: (port, key) => changeExternalApi("starting", externalBlocked(),
      () => gateway.configureExternalApi(true, port, key).then(() => true)),
    stop: () => {
      const current = snapshot()?.externalApi;
      if (!current || current.stopping || (!current.enabled && !current.running)) return Promise.resolve(false);
      return changeExternalApi("stopping", externalStopBlocked(),
        () => gateway.configureExternalApi(false, current.configuredPort, "").then(() => true));
    },
  };

  const callAttempts = (id: string) => gateway.callAttempts(id);
  const callPage = (query: CallQuery) => gateway.callPage(query);
  const commitSettings: CommitActions = {
    load: () => gateway.commitSettings(),
    save: (draft, dialogOpen) => run(() => gateway.setCommitSettings(draft), { blocked: blocked(), handlesError: dialogOpen }),
  };
  const globalPricing: GlobalPricingActions = {
    load: () => gateway.globalPricing(),
    save: (value, dialogOpen) => run(() => gateway.setGlobalPricing(value), { blocked: blocked(), handlesError: dialogOpen }),
  };
  const recording: RecordingActions = {
    load: () => gateway.detailedLogging(),
    disable: dialogOpen => run(() => gateway.disableDetailedLogging(), { blocked: blocked(), handlesError: dialogOpen }),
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
    if (!dirty() || !subscribed() || writing() || snapshot.loading()) return;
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
    if (!active || !visible() || writing() || loading()) return;
    writeError.set(undefined);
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

  async function discoverChannel(draft: ChannelDraft) {
    try {
      return await gateway.discoverChannel(draft);
    } catch (error) {
      if (draft.id) invalidate();
      throw error;
    }
  }

  const saveChannel: SaveChannel = async (draft, models, handlesError) => {
    const tested = snapshot()?.models.find(row => row.id === test()?.id);
    const saved = await run(() => gateway.saveChannel(draft, models), {
      handlesError: issue => {
        if (draft.id) invalidate();
        return handlesError(issue);
      },
    });
    if (active && saved && draft.id && tested?.channelId === draft.id) test.set(undefined);
    return saved;
  };
  const pricing = {
    load: (id: string) => gateway.modelPricing(id),
    save: (id: string, value: ModelPricing, dialogOpen: () => boolean) =>
      run(() => gateway.setModelPricing(id, value), { handlesError: dialogOpen }),
  };
  const limits: LimitsActions = {
    load: (id, version) => gateway.modelLimits(id, version),
    save: (id, version, value, dialogOpen) => run(() => gateway.setModelLimits(id, version, value), {
      blocked: blocked() || dirty(), rethrow: true,
      handlesError: () => {
        invalidate();
        return dialogOpen();
      },
    }),
  };
  const initializeCa = () => {
    void run(() => gateway.initializeCa(), { blocked: blocked() });
  };
  const setDefault = (id: string) => run(() => gateway.setDefault(id));
  const clearDefault = () => run(() => gateway.clearDefault(), { blocked: blocked() });
  const reorderModels = (previous: string[], ordered: string[], dialogOpen: () => boolean) =>
    run(() => gateway.reorderModels(previous, ordered), { blocked: blocked(), handlesError: dialogOpen });
  async function setModelsEnabled(ids: string[], enabled: boolean, dialogOpen: () => boolean) {
    const saved = await run(() => gateway.setModelsEnabled(ids, enabled), { blocked: blocked(), handlesError: dialogOpen });
    const tested = test();
    if (active && saved && tested && ids.includes(tested.id)) test.set(undefined);
    return saved;
  }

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
    return !!data && !test() && data.callCount === 0 && data.traceCount === 0;
  }

  async function testModel(model: ModelRow, requireDefault: boolean, kind: ModelTestKind) {
    if (!active || blocked() || dirty()) return;
    const { id, testVersion } = model;
    if (!testVersion || !model.origin || !snapshot()?.models.some(row =>
      row.id === id && row.testVersion === testVersion && (!requireDefault || row.isDefault))) return;
    writeError.set(undefined);
    const target = { id, testVersion, kind, firstUse: firstUse() || !!test()?.firstUse };
    test.set({ ...target, status: "testing" });
    try {
      const receipt = await gateway.testModel(model, requireDefault, kind);
      if (!active) return;
      const status = receipt.status === "ok" || receipt.status === "cancelled" ? receipt.status : "failed";
      test.set({ ...target, status, issue: credentialIssue(receipt.issue), receipt: receipt.callId.trim() ? receipt : undefined });
      if (status === "failed") invalidate();
    } catch (error) {
      if (active) {
        test.set({ ...target, status: "failed", issue: credentialIssue(error) });
        invalidate();
      }
    }
  }

  async function cancelTest() {
    const current = test();
    if (!active || current?.status !== "testing" || cancelling()) return;
    cancelling.set(true);
    writeError.set(undefined);
    test.set({ ...current, status: "stopping" });
    try {
      await gateway.cancelTest();
    } catch {
      if (active && test()?.status === "stopping") {
        test.set(current);
        writeError.set("nav.error");
      }
    } finally {
      if (active) cancelling.set(false);
    }
  }

  const testing: ModelTesting = {
    firstUse, nextStep: () => nextStep(snapshot(), test()),
    current: test, blocked, start: testModel, stop: cancelTest,
    dismiss: () => { if (!busy()) test.set(undefined); },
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

  const upgradeBackups = () => gateway.upgradeBackups();
  return {
    visible, snapshot, overview, range, callPage, callAttempts, callView, modelFilters, exporting,
    diagnostics, storage, upgradeBackups, recording, externalApi, commitSettings,
    writing, cursorBusy, cursorAppState, gatewayError, loading, loadFailed, refresh, discoverChannel,
    saveChannel, pricing, limits, globalPricing, initializeCa, caRequired, setDefault, clearDefault, reorderModels,
    setModelsEnabled, setCursorEnabled, disableFailed, retryDisable, testing,
  };
}

export function Desktop(props: { state: ReturnType<typeof createDesktopState> }) {
  const {
    snapshot, writing, gatewayError, loading, loadFailed, refresh, discoverChannel, saveChannel, setDefault,
    setCursorEnabled, testing, range, callView, disableFailed, retryDisable, cursorBusy, caRequired, initializeCa,
  } = props.state;
  const page = signal<Page>(pages[0]);
  const displayedRange = signal<DatedScope>();
  const modelView = createModelView(props.state.modelFilters);
  function showCalls(status: CallStatus, scope: CallScope, filters?: { source?: string; metric?: MetricKey }) {
    callView.reset(status, scope, filters);
    page.set(pages[1]);
  }
  const showTests = (id: string) => showCalls("all", { modelIds: [id] }, { source: "model_test" });
  const testDetails = signal<{ receipt: ModelTestReceipt; kind: ModelTestKind }>();
  function showTestDetails(receipt: ModelTestReceipt) {
    const current = testing.current();
    if (current?.receipt === receipt) testDetails.set({ receipt, kind: current.kind });
  }
  function showTestCall(id: string) {
    testDetails.set(undefined);
    callView.reset("all", null, { source: "model_test", searchMode: "call_id", search: id });
    page.set(pages[1]);
  }
  const showModels = () => page.set(pages[2]);
  const showSettings = () => page.set(pages[3]);
  let mounted = true;
  cleanup(() => { mounted = false; });
  function toggleCursor(enabled: boolean) {
    const current = snapshot();
    if (!current || current.cursorEnabled === enabled) return;
    if (enabled && current.cursorProxy.caState !== "ready") {
      caRequired.update(count => count + 1);
      showSettings();
      return;
    }
    void setCursorEnabled(enabled).then(outcome => {
      if (mounted && outcome === "ca_required") showSettings();
    });
  }
  const refreshLabel = () => loadFailed() ? t("nav.retry") : t("nav.refresh");
  function errorMessage() {
    const messages = [];
    const problem = gatewayError();
    if (problem) messages.push(t(problem));
    if (disableFailed()) messages.push(t("settings.disableUnsaved"));
    return messages.join(" ");
  }

  function startSetup(source: "overview" | "settings") {
    const data = snapshot();
    if (!data || testing.blocked()) return;
    const setup = modelSetup(data);
    if (source === "overview" || setup.step !== "test") modelView.reset();
    if (setup.step === "add") modelView.editing.set("");
    if (setup.step === "key" && setup.channel) modelView.editing.set(setup.channel.id);
    if (source === "overview" && setup.step === "test" && setup.model) modelView.confirming.set(setup.model);
    showModels();
  }

  return (
    <View class="min-h-0 flex-1 bg-background">
      <Header current={page()} select={page.set} />
      <View role="tabpanel" accessibilityLabel={page().title()} class="min-h-0 w-full max-w-[1420px] flex-1 self-center gap-3.5 px-5 py-3.5">
        <View class="h-9 shrink-0 flex-row items-center gap-1.5">
          <Text role="header" testID="page-title" class="min-w-0 flex-1 truncate text-[18px] font-semibold text-foreground">{page().title()}</Text>
          <If when={page().id === "overview" ? snapshot() : undefined}>
            {data => (
              <>
                <If when={data().models.length === 0}>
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
            {data => <ModelActions view={modelView} disabled={testing.blocked()} canReorder={data().models.length > 1} canBatch={data().channels.some(channel => channel.models.length > 0)} empty={data().models.length === 0 && data().channels.length === 0}
              noDefault={(data().channels.length > 0 || data().models.length > 0) && !data().models.some(row => row.isDefault)} />}
          </If>
          <Button
            testID="refresh"
            accessibilityLabel={refreshLabel()}
            tooltip={<Tooltip class="rounded-md bg-foreground px-2 py-1"><Text class="text-xs text-background">{refreshLabel()}</Text></Tooltip>}
            onPress={refresh}
            disabled={loading() || writing()}
            class="size-8 items-center justify-center rounded-lg hover:bg-capsule active:opacity-75 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Image src={refreshIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
          </Button>
        </View>
        <If when={errorMessage()}>
          {message => (
            <View class="shrink-0 flex-row items-center gap-2 rounded-lg bg-destructive/10 px-3 py-1">
              <Text role="alert" testID="desktop-error" class="min-w-0 flex-1 text-xs text-destructive">{message()}</Text>
              <If when={disableFailed()}>
                <Button testID="cursor-retry-disable" disabled={cursorBusy()} onPress={retryDisable}
                  accessibilityLabel={t("settings.retryDisable")}
                  class="h-7 shrink-0 justify-center rounded-md border border-destructive/30 px-2 hover:bg-destructive/10 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
                  <Text class="text-xs font-medium text-destructive">{t("settings.retryDisable")}</Text>
                </Button>
              </If>
            </View>
          )}
        </If>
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
                    onScope={displayedRange.set} onSetup={() => startSetup("overview")} testing={testing} />
                </If>
                <If when={page().id === "models"}>
                  <Models view={modelView} channels={data().channels} models={data().models} testing={testing} pricing={props.state.pricing} limits={props.state.limits}
                    onHistory={id => showCalls("all", { modelIds: [id] })} onTestHistory={showTests} onTestDetails={showTestDetails}
                    clearDefault={props.state.clearDefault} reorderModels={props.state.reorderModels} setModelsEnabled={props.state.setModelsEnabled}
                    discoverChannel={discoverChannel} saveChannel={saveChannel} setDefault={setDefault} />
                </If>
                <If when={page().id === "calls" && props.state.visible()}>
                  <Calls snapshot={data} query={props.state.callPage} queryAttempts={props.state.callAttempts} exporting={props.state.exporting} view={callView} />
                </If>
              </View>
            )}
          </If>
        }>
          <Settings snapshot={snapshot} testing={testing} diagnostics={props.state.diagnostics} storage={props.state.storage} upgradeBackups={props.state.upgradeBackups}
            recording={props.state.recording} externalApi={props.state.externalApi} globalPricing={props.state.globalPricing} onTestHistory={showTests} onTestDetails={showTestDetails}
            commits={props.state.commitSettings} caRequired={caRequired()} initializeCa={initializeCa} writing={writing()} onModels={() => startSetup("settings")}
            onEditChannel={channel => {
              if (testing.blocked()) return;
              modelView.editing.set(channel.id);
              showModels();
            }} />
        </If>
      </View>
      <StatusBar
        snapshot={snapshot()}
        cursorAppState={props.state.cursorAppState()}
        busy={cursorBusy()}
        setCursorEnabled={toggleCursor}
        onModels={showModels}
        onSettings={showSettings}
      />
      <If when={testDetails()}>
        {details => <ModelTestDetails receipt={details().receipt} kind={details().kind} query={props.state.callAttempts} onHistory={showTestCall} close={() => testDetails.set(undefined)} />}
      </If>
    </View>
  );
}
