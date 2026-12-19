import type { ChannelRow, ModelRow, ModelTestReceipt, Snapshot } from "cursor-byok/native";
import { computed, effect, Image, signal, type Signal, Text, token, View } from "nsh";
import { Button, Radio, RadioGroup, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import closeIcon from "../../assets/mdi/close.svg";
import type { CredentialIssue } from "../ui/GatewayError";
import { protocolLabel } from "./ModelProtocol";

const kinds = ["text", "tool", "image"] as const;
export const toolProbe = "byok_probe({value:42})";
export type ModelTestKind = (typeof kinds)[number];

export interface ModelTestState {
  id: string;
  testVersion: string;
  kind: ModelTestKind;
  firstUse: boolean;
  status: "testing" | "stopping" | "cancelled" | "ok" | "failed";
  issue?: CredentialIssue;
  receipt?: ModelTestReceipt;
}

export interface ModelTesting {
  current: () => ModelTestState | undefined;
  firstUse: () => boolean;
  nextStep: () => string | undefined;
  blocked: () => boolean;
  start: (model: ModelRow, requireDefault: boolean, kind: ModelTestKind) => Promise<void>;
  stop: () => Promise<void>;
  dismiss: () => void;
}

export function modelConfirmation(selected: Signal<ModelRow | null>, models: () => ModelRow[] | undefined) {
  const current = computed(() => {
    const preview = selected();
    if (!preview) return;
    return models()?.find(row => row.id === preview.id && row.testVersion === preview.testVersion
      && row.origin === preview.origin && row.protocol === preview.protocol
      && row.channelId === preview.channelId && row.model === preview.model);
  });
  effect(() => {
    if (selected() && models() && !current()) selected.set(null);
  });
  return current;
}

export function testedModel(models: ModelRow[], test: ModelTestState | undefined) {
  return test && models.find(row => row.id === test.id && row.testVersion === test.testVersion);
}

export function nextStep(data: Snapshot | undefined, test: ModelTestState | undefined) {
  if (!data || !test?.firstUse || test.kind !== "text") return;
  const model = testedModel(data.models, test);
  if (!model) return;
  if (test.issue) return t(test.issue);
  if (test.status === "failed" || test.status === "cancelled") return t("setup.retry");
  if (test.status !== "ok" || !model.supportsAgent) return;
  if (data.cursorProxy.caState !== "ready") return t("setup.trustCa", { page: t("nav.settings") });
  if (!data.cursorEnabled) return t("setup.switchOn", { name: t("settings.localInference") });
  if (data.editorUnsupportedMode) return t("settings.unsupportedMode");
  return t("setup.cursorReady");
}

export function testStatus(kind: ModelTestKind, status: ModelTestState["status"]) {
  return kind === "text" ? t(`settings.${status}`) : t(`modelTest.${kind}Status.${status}`);
}

export function testTitle(kind: ModelTestKind) {
  return kind === "text" ? t("modelTest.title") : t(`modelTest.${kind}Title`);
}

function confirmation(kind: ModelTestKind) {
  if (kind === "image") return t("modelTest.confirmImage");
  if (kind === "tool") return t("modelTest.confirmTool", { probe: toolProbe });
  return t("settings.confirm");
}

function StopTest(props: { scope: "models" | "settings"; testing: ModelTesting }) {
  return (
    <Button
      testID={`${props.scope}-stop`}
      disabled={props.testing.current()?.status === "stopping"}
      onPress={props.testing.stop}
      class="h-8 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
    >
      <Text class="text-[13px] font-medium text-foreground">{t("settings.stop")}</Text>
    </Button>
  );
}

export function DetachedTest(props: { scope: "models" | "settings"; models: ModelRow[]; testing: ModelTesting }) {
  const pending = computed(() => {
    const test = props.testing.current();
    if (test && (test.status === "testing" || test.status === "stopping") && !testedModel(props.models, test)) return test;
  });
  return (
    <If when={pending()}>{test => (
      <View class="shrink-0 flex-row items-center gap-2 rounded-lg border border-border bg-card px-3 py-2">
        <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{t("modelTest.stableId", { id: test().id })}</Text>
        <Text accessibilityLiveRegion="polite" class="text-[13px] text-muted-foreground">{testStatus(test().kind, test().status)}</Text>
        <StopTest scope={props.scope} testing={props.testing} />
      </View>
    )}</If>
  );
}

export function SetupHint(props: { message: string }) {
  return (
    <Text testID="setup-next" role="text" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">
      {props.message}
    </Text>
  );
}

export function ModelTest(props: {
  scope: "models" | "settings";
  model: ModelRow;
  channel?: ChannelRow;
  testing: ModelTesting;
  confirming: boolean;
  onDetails: (receipt: ModelTestReceipt) => void;
  onHistory: (id: string) => void;
  setConfirming: (confirming: boolean) => void;
}) {
  const selection = signal<Pick<ModelTestState, "id" | "testVersion" | "kind">>();
  const kind = (): ModelTestKind => {
    const target = selection();
    return props.confirming && target?.id === props.model.id && target.testVersion === props.model.testVersion ? target.kind : "text";
  };
  effect(() => {
    if (selection() && kind() === "text") selection.set(undefined);
  });
  const result = () => {
    const test = props.testing.current();
    return test?.id === props.model.id && test.testVersion === props.model.testVersion ? test : undefined;
  };
  const status = () => result()?.status;
  const running = () => status() === "testing" || status() === "stopping";
  const noGrant = () => props.channel?.hasEnabledGrant === false;
  const recipient = computed(() => {
    const { origin, testVersion } = props.model;
    const url = URL.parse(origin);
    if (!testVersion || !url || !["https:", "http:"].includes(url.protocol) || url.origin !== origin) return;
    const channel = props.channel?.name ?? t("channels.unassigned");
    return channel === url.host ? url.origin : `${url.origin} · ${channel}`;
  });
  const stableId = () => t("modelTest.stableId", { id: props.model.id });
  const target = () => {
    const { name, model, protocol } = props.model;
    return [protocolLabel(protocol), model, ...(model !== name ? [name] : [])].join(" · ");
  };

  function selectKind(kind: ModelTestKind) {
    const { id, testVersion } = props.model;
    selection.set(kind === "text" ? undefined : { id, testVersion, kind });
  }

  function send() {
    if (props.testing.blocked() || !props.confirming || !recipient() || noGrant()) return;
    const model = props.model;
    const requireDefault = props.scope === "settings";
    const confirmedKind = kind();
    props.setConfirming(false);
    void props.testing.start(model, requireDefault, confirmedKind);
  }

  return (
    <View class={props.confirming ? "gap-2" : "flex-row items-center gap-2"}>
      <View class={props.confirming ? "min-w-0 gap-1" : "min-w-0 flex-1 gap-1"}>
        <Text class="truncate text-[13px] font-medium text-foreground" tooltip={
          <Tooltip class="max-w-[400px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
            <Text class="text-xs text-foreground">{target()}</Text>
          </Tooltip>
        }>{target()}</Text>
        <If when={props.confirming}>
          <Text role="text" testID="test-stable-id" accessibilityLabel={stableId()} class="truncate text-xs text-muted-foreground" tooltip={
            <Tooltip class="max-w-[400px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
              <Text class="text-xs text-foreground">{stableId()}</Text>
            </Tooltip>
          }>{stableId()}</Text>
          <If when={recipient()} else={
            <Text role="alert" testID="test-unknown-recipient" class="text-xs text-destructive">{t("settings.unknownRecipient")}</Text>
          }>
            {name => <>
              <Text role="text" testID="test-recipient" accessibilityLabel={name()} class="truncate text-xs font-medium text-foreground" tooltip={
                <Tooltip class="max-w-[400px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                  <Text class="text-xs text-foreground">{name()}</Text>
                </Tooltip>
              }>{name()}</Text>
              <If when={noGrant()} else={
                <Text testID="test-confirmation" role="alert" class="text-xs text-muted-foreground">
                  {confirmation(kind())}
                </Text>
              }>
                <Text testID="test-no-grant" role="alert" class="text-xs text-destructive">{t("channels.noKey")}</Text>
              </If>
            </>}
          </If>
        </If>
        <If when={props.model.protocol === "gemini" && (props.confirming ? kind() : result()?.kind ?? "text") === "text"}>
          <Text class="text-xs text-muted-foreground">{t("models.geminiLimit")}</Text>
        </If>
        <If when={props.confirming ? undefined : result()?.issue} else={
          <If when={!props.confirming && status() ? props.testing.nextStep() : undefined}>
            {message => <SetupHint message={message()} />}
          </If>
        }>
          {issue => <Text testID="test-credential-error" role="alert" class="text-xs text-destructive">{t(issue())}</Text>}
        </If>
      </View>
      <If when={props.confirming} else={
        <>
          <If when={result()}>
            {test => (
              <Text testID="test-status" accessibilityLiveRegion="polite" class={`text-[13px] ${test().status === "ok" ? "text-primary" : test().status === "failed" ? "text-destructive" : "text-muted-foreground"}`}>
                {testStatus(test().kind, test().status)}
              </Text>
            )}
          </If>
          <If when={running()}>
            <StopTest scope={props.scope} testing={props.testing} />
          </If>
          <If when={result()?.receipt}>
            {receipt => (
              <Button testID={`${props.scope}-test-details-${props.model.id}`} hasPopup onPress={() => props.onDetails(receipt())}
                accessibilityLabel={testTitle(result()!.kind)} accessibilityDescription={target()}
                class="h-8 shrink-0 justify-center rounded-lg px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                <Text class="text-[13px] font-medium text-primary">{t("modelTest.details")}</Text>
              </Button>
            )}
          </If>
          <If when={status() && !running()}>
            <Button testID={`${props.scope}-test-history-${props.model.id}`} onPress={() => props.onHistory(props.model.id)}
              accessibilityLabel={t("models.testHistory")} accessibilityDescription={target()}
              class="h-8 shrink-0 justify-center rounded-lg px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-[13px] font-medium text-primary">{t("models.testHistory")}</Text>
            </Button>
          </If>
          <If when={!running() && props.scope === "settings"}>
            <Button
              testID="settings-test"
              disabled={props.testing.blocked() || noGrant()}
              onPress={() => props.setConfirming(true)}
              class="h-8 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="text-[13px] font-medium text-foreground">{t("settings.test")}</Text>
            </Button>
          </If>
          <If when={!running() && props.scope === "models"}>
            <Button testID="models-dismiss" accessibilityLabel={t("models.dismiss")} onPress={props.testing.dismiss}
              class="size-6 items-center justify-center rounded-md hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
              <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
            </Button>
          </If>
        </>
      }>
        <View class="flex-row items-center gap-2">
          <Button
            testID={props.scope === "models" ? "models-cancel-test" : "settings-cancel"}
            onPress={() => props.setConfirming(false)}
            class="h-8 shrink-0 justify-center rounded-lg px-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-[13px] font-medium text-foreground">{t("settings.cancel")}</Text>
          </Button>
          <Button
            testID={`${props.scope}-send`}
            disabled={props.testing.blocked() || !recipient() || noGrant()}
            onPress={send}
            class="h-8 shrink-0 justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-[13px] font-medium text-primary-foreground">{t("settings.send")}</Text>
          </Button>
          <View class="min-w-0 flex-1" />
          <RadioGroup axis="horizontal" accessibilityLabel={t("modelTest.kind")} class="h-8 shrink-0 flex-row items-center gap-0.5 rounded-lg border border-border bg-capsule p-0.5">
            <Each of={kinds}>{value => (
              <Radio testID={`test-kind-${value()}`} accessibilityLabel={t(`modelTest.${value()}`)} checked={kind() === value()}
                disabled={props.testing.blocked() || !recipient() || noGrant()}
                onChange={({ checked }) => { if (checked) selectKind(value()); }}
                class={`h-6 justify-center rounded-md px-2.5 focus-visible:ring-2 focus-visible:ring-primary disabled:opacity-50 ${kind() === value() ? "bg-selected shadow-sm" : "hover:bg-muted"}`}>
                <Text class={kind() === value() ? "text-xs font-semibold text-foreground" : "text-xs text-muted-foreground"}>{t(`modelTest.${value()}`)}</Text>
              </Radio>
            )}</Each>
          </RadioGroup>
        </View>
      </If>
    </View>
  );
}
