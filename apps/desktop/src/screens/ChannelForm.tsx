import type { ChannelDraft, ChannelRow, DiscoveredModel, Gateway, ModelContextHint } from "cursor-byok/native";
import { cleanup, computed, effect, Image, List, Scroll, signal, Text, token, View, type InputRef } from "nsh";
import { Button, Checkbox, Dialog, Input, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import closeIcon from "../../assets/mdi/close.svg";
import eyeOffIcon from "../../assets/mdi/eye-off.svg";
import eyeIcon from "../../assets/mdi/eye.svg";
import { credentialIssue, type CredentialIssue } from "../ui/GatewayError";
import { DEFAULT_TOAST_TIMEOUT, ToastViewport, useToast } from "../ui/Toast";
import { sameChannelRevision, sameScope } from "./ChannelAccess";
import { ChannelSpecs, hasSpecs } from "./ChannelSpecs";
import { protocols, ProtocolSelector } from "./ModelProtocol";

const fieldClass = "h-8 min-w-0 rounded-lg border border-input bg-background px-2.5 text-[13px] text-foreground placeholder:text-muted-foreground focus:border-primary disabled:opacity-50";
const buttonClass = "h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

export type SaveChannel = (
  draft: ChannelDraft,
  models: string[],
  declaredContexts: ModelContextHint[],
  handlesError: (issue?: CredentialIssue) => boolean,
) => Promise<boolean>;

export function ChannelForm(props: {
  channel?: ChannelRow;
  loadApiKey: Gateway["channelApiKey"];
  discover: Gateway["discoverChannel"];
  save: SaveChannel;
  close: (saved: boolean) => void;
}) {
  const channel = props.channel;
  const title = () => channel ? t("channels.edit") : t("channels.create");
  const protocol = signal(channel?.protocol ?? protocols[0].value);
  const name = signal(channel?.name ?? "");
  const baseUrl = signal(channel?.baseUrl ?? "");
  const apiKey = signal("");
  const loadedKey = signal<string | null>(null);
  const loadingKey = signal(!!channel?.hasEnabledGrant);
  const keyLoadError = signal<CredentialIssue>();
  const showKey = signal(false);
  let keyTouched = false;
  const savedModels = channel?.models.map(row => row.model) ?? [];
  const savedSelection = channel?.models.filter(row => row.selected).map(row => row.model) ?? [];
  const selected = signal(savedSelection);
  const catalog = signal(savedModels);
  const declarations = signal(new Map<string, DiscoveredModel>());
  const inspecting = signal<string>();
  const details = computed(() => {
    const id = inspecting();
    return id ? declarations().get(id) : undefined;
  });
  const search = signal("");
  const manual = signal(false);
  const modelId = signal("");
  const discovery = signal<"idle" | "loading" | "empty" | "loaded">("idle");
  const saving = signal(false);
  const failure = signal<CredentialIssue | "channels.failed" | "channels.saveFailed">();
  const stale = signal(false);
  const current = () => !channel || sameChannelRevision(channel, props.channel);
  const readOnly = () => stale() || saving();
  const toast = useToast();
  const attempted = signal<"fetch" | "save">();
  const attemptTick = signal(0);
  const fetching = () => discovery() === "loading";
  const useFullUrl = () => !!channel?.useFullUrl && baseUrl().trim() === channel.baseUrl && protocol() === channel.protocol;
  const sameDestination = () => !!channel && !stale() && sameScope(channel, {
    baseUrl: baseUrl().trim(), protocol: protocol(), useFullUrl: useFullUrl(),
  });
  const hasSavedKey = () => sameDestination() && channel!.hasEnabledGrant;
  const canReuseKey = () => hasSavedKey() && !keyLoadError();
  const scopeNote = () => {
    if (!channel) return t("models.savedKeyNote");
    if (!sameDestination()) return apiKey().trim() ? t("models.savedKeyNote") : t("channels.resetKeys");
    if (channel.hasEnabledGrant && !(loadedKey() !== null && apiKey().trim() === loadedKey()) && !keyLoadError()) {
      return t("channels.rotateKey");
    }
    return t("models.savedKeyNote");
  };
  const address = computed(() => URL.parse(baseUrl().trim()));
  const hasEndpointPath = () => {
    const path = address()?.pathname.replace(/\/+$/, "").toLowerCase();
    return !!path && (/(?:^|\/)(?:chat\/completions|completions|responses|messages|models?)$/.test(path)
      || (protocol() === "gemini" && (/\/models\//.test(path) || /:(?:generatecontent|streamgeneratecontent)$/.test(path))));
  };
  const invalidUrl = () => {
    const url = address();
    return !url?.hostname || !["https:", "http:"].includes(url.protocol) || !!url.username || !!url.password || /[?#]/.test(baseUrl()) || (!useFullUrl() && hasEndpointPath());
  };
  const missingKey = () => !hasSavedKey() && !apiKey().trim();
  const pendingManual = () => manual() && !!modelId().trim();
  const error = computed(() => {
    if (stale() || !attempted()) return "";
    if (invalidUrl()) return hasEndpointPath() && !useFullUrl() ? t("channels.endpointUrl") : t("channels.invalidUrl");
    if (missingKey()) return channel && !sameDestination() ? t("channels.newKey") : t("channels.keyRequired");
    if (attempted() === "save" && !channel && !selected().length && !pendingManual()) return t("channels.selectOne");
    return "";
  });
  const manualError = () => attempted() === "save" && pendingManual() && !error() && !stale();
  const matches = computed(() => {
    const query = search().trim().toLowerCase();
    return query ? catalog().filter(id => id.toLowerCase().includes(query)) : catalog();
  });
  let addressInput: InputRef;
  let keyInput: InputRef;
  let manualInput: InputRef;
  let discoverySequence = 0;
  let active = true;
  if (channel?.hasEnabledGrant) {
    void props.loadApiKey(channel.id).then(saved => {
      if (!active || keyTouched || stale() || !saved) return;
      loadedKey.set(saved);
      apiKey.set(saved);
    }, reason => {
      if (!active || keyTouched || stale()) return;
      const issue = credentialIssue(reason);
      if (issue) keyLoadError.set(issue);
    }).finally(() => {
      if (active) loadingKey.set(false);
    });
  }
  cleanup(() => {
    active = false;
    apiKey.set("");
    loadedKey.set(null);
    showKey.set(false);
    toast.clear("channels-form");
  });

  effect(() => {
    attemptTick();
    if (stale()) {
      toast.show({
        id: "channels-form",
        testID: "channels-save-error",
        tone: "error",
        message: () => t("channels.stale"),
        timeout: null,
      });
      return;
    }
    const validation = error();
    if (validation) {
      toast.show({
        id: "channels-form",
        testID: "models-error",
        tone: "error",
        message: () => validation,
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    if (manualError()) {
      toast.show({
        id: "channels-form",
        testID: "channels-manual-error",
        tone: "error",
        message: () => t("channels.pendingId"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    const fail = failure();
    if (fail && attempted() === "fetch") {
      toast.show({
        id: "channels-form",
        testID: "channels-fetch-error",
        tone: "error",
        message: () => t(fail),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    if (fail && attempted() === "save") {
      toast.show({
        id: "channels-form",
        testID: "channels-save-error",
        tone: "error",
        message: () => t(fail),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    const keyIssue = keyLoadError();
    if (keyIssue) {
      toast.show({
        id: "channels-form",
        testID: "channels-key-error",
        tone: "error",
        message: () => t(keyIssue),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    toast.clear("channels-form");
  });

  function setCatalog(models: DiscoveredModel[]) {
    inspecting.set(undefined);
    declarations.set(new Map(models.filter(hasSpecs).map(model => [model.id, model])));
    catalog.set([...new Set([...savedModels, ...selected(), ...models.map(model => model.id)])]);
  }

  function invalidate() {
    discoverySequence++;
    failure.set(undefined);
    discovery.set("idle");
    setCatalog([]);
    search.set("");
  }

  function sameHost(left: string, right: string) {
    const a = URL.parse(left.trim());
    const b = URL.parse(right.trim());
    return !!a?.host && !!b?.host && a.protocol === b.protocol && a.host === b.host;
  }

  function resetScope() {
    keyTouched = true;
    keyLoadError.set(undefined);
    apiKey.set("");
    loadedKey.set(null);
    showKey.set(false);
    selected.set(savedSelection);
    modelId.set("");
    invalidate();
  }

  effect(() => {
    if (saving() || stale() || current()) return;
    stale.set(true);
    resetScope();
  });

  function changeUrl(value: string) {
    const previous = baseUrl();
    if (value.trim() !== previous.trim()) {
      if (!channel) {
        invalidate();
      } else if (sameHost(previous, value)) {
        selected.set(savedSelection);
        modelId.set("");
        invalidate();
      } else {
        resetScope();
      }
    }
    baseUrl.set(value);
  }

  function changeProtocol(value: string) {
    if (protocol() === value) return;
    selected.set(savedSelection);
    modelId.set("");
    invalidate();
    protocol.set(value);
  }

  function draft(action: "fetch" | "save"): ChannelDraft | undefined {
    if (!active || readOnly() || fetching() || loadingKey() || !current()) return;
    failure.set(undefined);
    attempted.set(action);
    attemptTick.update(count => count + 1);
    if (error()) {
      if (invalidUrl()) addressInput.focus();
      else if (missingKey()) keyInput.focus();
      return;
    }
    if (manualError()) {
      manualInput.focus();
      return;
    }
    const enteredKey = apiKey().trim();
    const unchangedKey = sameDestination() && loadedKey() !== null && enteredKey === loadedKey();
    return {
      id: channel?.id ?? "",
      revision: channel?.revision ?? "",
      name: name().trim() || address()!.host,
      protocol: protocol(),
      baseUrl: baseUrl().trim(),
      apiKey: unchangedKey ? "" : enteredKey,
      useFullUrl: useFullUrl(),
    };
  }

  async function fetchModels() {
    const input = draft("fetch");
    if (!input) return;
    const request = ++discoverySequence;
    discovery.set("loading");
    setCatalog([]);
    try {
      const models = await props.discover(input);
      if (!active || request !== discoverySequence || !current()) return;
      setCatalog(models);
      search.set("");
      discovery.set(models.length ? "loaded" : "empty");
    } catch (reason) {
      if (!active || request !== discoverySequence || !current()) return;
      discovery.set("idle");
      failure.set(credentialIssue(reason) ?? "channels.failed");
    }
  }

  function toggle(id: string, checked: boolean) {
    if (readOnly()) return;
    selected.update(previous => checked ? [...new Set([...previous, id])] : previous.filter(item => item !== id));
  }

  function closeManual() {
    modelId.set("");
    manual.set(false);
  }

  function addManual() {
    const id = modelId().trim();
    if (!id || readOnly()) return;
    if (!catalog().includes(id)) catalog.update(previous => [id, ...previous]);
    toggle(id, true);
    closeManual();
    search.set("");
  }

  async function save() {
    const input = draft("save");
    if (!input) return;
    const declaredContexts: ModelContextHint[] = selected().flatMap(id => {
      const declared = declarations().get(id);
      const tokens = declared?.contextWindowTokens && declared.contextWindowTokens > 0
        ? declared.contextWindowTokens
        : declared?.maxInputTokens;
      return tokens != null && Number.isSafeInteger(tokens) && tokens > 0 && tokens <= 2_147_483_647
        ? [{ model: id, contextWindowTokens: tokens }]
        : [];
    });
    saving.set(true);
    try {
      const saved = await props.save(input, selected(), declaredContexts, issue => {
        if (active) failure.set(issue ?? "channels.saveFailed");
        return active;
      });
      if (!active) return;
      if (saved) props.close(true);
      else if (!failure()) failure.set("channels.saveFailed");
    } finally {
      if (active) saving.set(false);
    }
  }

  return (<>
    <Dialog
      accessibilityLabel={title()}
      animation="fade"
      backdropTestID="channels-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()}
      closeOnEscape={!saving()}
      closeOnSwipe={false}
      onOpenChange={() => { if (!saving()) props.close(false); }}
      class="m-auto h-[82%] max-h-[500px] w-[90%] max-w-[820px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="shrink-0 flex-row items-center gap-3 border-b border-border bg-muted/50 px-[18px] py-2.5">
        <Text role="header" class="min-w-0 flex-1 text-sm font-semibold text-foreground">{title()}</Text>
        <Text class="text-xs font-medium text-muted-foreground">{t("models.protocol")}</Text>
        <ProtocolSelector value={protocol()} select={changeProtocol} disabled={readOnly()} />
        <Button testID="channels-close" style={{ userSelect: "none" }} accessibilityLabel={t("channels.close")} disabled={saving()} onPress={() => props.close(false)}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <View selectable class="min-h-0 flex-1 flex-row">
        <Scroll class="min-h-0 w-[47%] border-r border-border" contentClass="gap-2.5 px-[18px] py-3">
          <If when={protocol() === "gemini"}>
            <Text testID="models-gemini-limit" role="text" class="text-xs text-muted-foreground">{t("models.geminiLimit")}</Text>
          </If>
          <View class="gap-1">
            <Text class="text-xs font-medium text-foreground">{t("models.url")}</Text>
            <Input testID="models-url" ref={input => { addressInput = input; }} value={baseUrl()} disabled={readOnly()}
              accessibilityLabel={t("models.url")} accessibilityState={{ invalid: !!attempted() && invalidUrl() }}
              autoFocus={!channel} autoComplete="off" autoCorrect={false} autoCapitalize="none" keyboardType="url"
              placeholder="https://api.example.com" returnKeyType="next" onSubmit={() => keyInput.focus()}
              onChange={({ value }) => changeUrl(value)} class={`${fieldClass} ${!!attempted() && invalidUrl() ? "border-destructive" : ""}`} />
          </View>
          <View class="gap-1">
            <Text class="text-xs font-medium text-foreground">{t("models.apiKey")}</Text>
            <View class={`h-8 flex-row items-center gap-1 rounded-lg border bg-background pl-2.5 pr-1 focus-within:border-primary ${!!attempted() && missingKey() ? "border-destructive" : "border-input"}`}>
              <Input testID="models-api-key" ref={input => { keyInput = input; }} value={apiKey()} disabled={readOnly()}
                accessibilityLabel={t("models.apiKey")} accessibilityState={{ invalid: !!attempted() && missingKey() }}
                masked={!showKey()} autoComplete="off" autoCorrect={false} autoCapitalize="none" placeholder={canReuseKey() ? t("channels.keepKey") : ""}
                onChange={({ value }) => { keyTouched = true; keyLoadError.set(undefined); apiKey.set(value); invalidate(); }}
                class="h-7 min-w-0 flex-1 text-[13px] text-foreground placeholder:text-muted-foreground disabled:opacity-50" />
              <Button
                testID="models-api-key-toggle"
                style={{ userSelect: "none" }}
                disabled={readOnly() || loadingKey()}
                accessibilityLabel={showKey() ? t("channels.hideKey") : t("channels.showKey")}
                onPress={() => showKey.update(value => !value)}
                class="size-6 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
              >
                <Image src={showKey() ? eyeOffIcon : eyeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
              </Button>
            </View>
          </View>
          <View class="gap-1">
            <Text class="text-xs font-medium text-foreground">{t("channels.name")}</Text>
            <Input testID="channels-name" value={name()} disabled={readOnly()} accessibilityLabel={t("channels.name")}
              placeholder={address()?.host || t("channels.nameHint")} autoCorrect={false} autoCapitalize="none"
              onChange={({ value }) => { name.set(value); if (fetching()) invalidate(); }} class={fieldClass} />
          </View>
          <View class="flex-row items-center gap-2.5 pt-1">
            <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{t("channels.fetchNote")}</Text>
            <Button testID="channels-fetch" style={{ userSelect: "none" }} disabled={readOnly() || fetching() || loadingKey()} onPress={fetchModels}
              class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-accent px-3 transition-colors duration-150 hover:opacity-80 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-[13px] font-semibold text-primary">{fetching() ? t("channels.loading") : t("channels.fetch")}</Text>
            </Button>
          </View>
        </Scroll>
        <View class="min-w-0 flex-1 gap-2 px-4 py-3">
          <View class="shrink-0 flex-row items-center gap-2">
            <Text role="header" class="text-[13px] font-semibold text-foreground">{t("channels.models")}</Text>
            <Text testID="channels-count" class="min-w-0 flex-1 truncate text-xs tabular-nums text-muted-foreground">{t("channels.selected", { count: String(selected().length) })}</Text>
            <Button testID="channels-manual" style={{ userSelect: "none" }} disabled={readOnly()} onPress={() => manual() ? closeManual() : manual.set(true)}
              class="h-6 cursor-pointer justify-center rounded-lg px-2 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-primary">{manual() ? t("models.cancel") : t("channels.manual")}</Text>
            </Button>
          </View>
          <If when={manual()} else={
            <If when={catalog().length > 0}>
              <Input testID="channels-search" value={search()} placeholder={t("channels.search")} accessibilityLabel={t("channels.search")}
                autoCorrect={false} autoCapitalize="none" onChange={({ value }) => search.set(value)} class={fieldClass} />
            </If>
          }>
            <View class="shrink-0 flex-row items-center gap-2">
              <Input testID="channels-manual-id" ref={input => { manualInput = input; }} value={modelId()} disabled={readOnly()} autoFocus placeholder={t("models.model")}
                accessibilityState={{ invalid: manualError() }}
                accessibilityLabel={t("models.model")} autoCorrect={false} autoCapitalize="none"
                onChange={({ value }) => modelId.set(value)} onSubmit={addManual} class={`${fieldClass} flex-1 ${manualError() ? "border-destructive" : ""}`} />
              <Button testID="channels-manual-add" style={{ userSelect: "none" }} disabled={readOnly() || !modelId().trim()} onPress={addManual} class={buttonClass}>
                <Text class="text-xs font-medium text-foreground">{t("channels.addId")}</Text>
              </Button>
            </View>
          </If>
          <If when={discovery() === "empty"}>
            <Text accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("channels.empty")}</Text>
          </If>
          <If when={matches().length > 0} else={
            <View class="min-h-0 flex-1 items-center justify-center px-4">
              <Text class="text-center text-[13px] text-muted-foreground">{fetching() ? t("channels.loading") : catalog().length ? t("models.noResults") : discovery() === "idle" && !failure() ? t("channels.start") : ""}</Text>
            </View>
          }>
            <List each={matches()} keyExtractor={(id: string) => id} estimatedItemSize={32} class="min-h-0 flex-1">
              {model => {
                const checked = () => selected().includes(model());
                const isDefault = () => model() === channel?.defaultModel;
                return (
                  <View class="h-8 flex-row items-center gap-1">
                    <Checkbox testID={`channels-model-${model()}`} style={{ userSelect: "none" }} accessibilityLabel={model()} checked={checked()} disabled={readOnly()}
                      onChange={({ checked }) => toggle(model(), checked)}
                      class="h-8 min-w-0 flex-1 cursor-pointer flex-row items-center gap-2 rounded-lg px-2 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                      indicatorClass="size-3.5 items-center justify-center rounded border border-input checked:border-action checked:bg-action"
                      indicator={<If when={checked()}><Text class="text-[10px] font-semibold text-primary-foreground">✓</Text></If>}>
                      <Text class="min-w-0 flex-1 truncate text-[13px] text-foreground" tooltip={
                        <Tooltip class="max-w-[380px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                          <Text class="text-xs text-foreground">{model()}</Text>
                        </Tooltip>
                      }>{model()}</Text>
                      <If when={isDefault()}><Text class="text-xs font-semibold text-primary">{t("models.defaultModel")}</Text></If>
                    </Checkbox>
                    <If when={declarations().has(model())}>
                      <Button testID={`channels-specs-${model()}`} style={{ userSelect: "none" }} hasPopup disabled={readOnly()} onPress={() => inspecting.set(model())}
                        accessibilityLabel={t("channels.specsNote")} accessibilityDescription={model()}
                        class="h-6 shrink-0 cursor-pointer justify-center rounded-md bg-accent px-2 transition-colors duration-150 hover:opacity-80 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
                        <Text class="text-xs font-medium text-primary">{t("channels.specs")}</Text>
                      </Button>
                    </If>
                  </View>
                );
              }}
            </List>
          </If>
          <If when={channel}>
            <Text class="shrink-0 text-xs text-muted-foreground">{t("channels.disableNote")}</Text>
          </If>
        </View>
      </View>
      <View class="shrink-0 flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <View selectable class="min-w-0 flex-1">
          <Text testID="channels-key-note" role="text" class="text-xs text-muted-foreground">{stale() ? "" : scopeNote()}</Text>
        </View>
        <Button
          testID="models-cancel"
          disabled={saving()}
          onPress={() => props.close(false)}
          class={buttonClass}
        >
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button
          testID="models-save"
          disabled={readOnly() || fetching() || loadingKey()}
          onPress={save}
          class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
    <If when={details()}>{model => <ChannelSpecs model={model()} close={() => inspecting.set(undefined)} />}</If>
  </>);
}
