import type { ExternalApiState, Snapshot } from "cursor-byok/native";
import { cleanup, effect, platform, signal, Text, View, type ViewRef } from "nsh";
import { Button, Dialog, Input } from "nsh/base";
import { t } from "nsh/i18n";
import { credentialIssue, type CredentialIssue } from "../ui/GatewayError";
import { DEFAULT_TOAST_TIMEOUT, ToastViewport, useToast } from "../ui/Toast";

export type ExternalApiChange = "starting" | "stopping";

export interface ExternalApiActions {
  pending(): ExternalApiChange | undefined;
  blocked(): boolean;
  stopBlocked(): boolean;
  configure(port: number, key: string): Promise<boolean>;
  stop(): Promise<boolean>;
}

interface ExternalProps {
  current: Snapshot["externalApi"];
  actions: ExternalApiActions;
}

const buttonClass = "h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const fieldClass = "h-8 rounded-lg border border-input bg-background px-2.5 text-[13px] text-foreground disabled:opacity-50 focus:border-primary placeholder:text-muted-foreground";
const address = (port: number) => `http://127.0.0.1:${port}/byok/v1`;

function ApiAddress(props: { port: number; disabled: boolean }) {
  const value = () => address(props.port);
  const selected = signal(false);
  let area: ViewRef;
  return (
    <View class="flex-row flex-wrap items-center gap-2">
      <View selectable ref={view => { area = view; }} onSelectionChange={({ text }) => selected.set(text === value())}>
        <Text testID="external-address" accessibilityLabel={value()} class="font-mono text-[13px] font-medium text-foreground">{value()}</Text>
      </View>
      <Button testID="external-copy" accessibilityLabel={t("external.select")} selected={selected()} disabled={props.disabled}
        onPress={() => area.selectAll()}
        class={`h-7 justify-center rounded-lg px-2 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
          selected() ? "bg-accent" : "hover:bg-muted"
        }`}>
        <Text class="text-xs font-medium text-primary">{t("external.select")}</Text>
      </Button>
      <If when={selected()}>
        <Text testID="external-copy-hint" role="text" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">
          {t("external.shortcut", { shortcut: platform.os === "macos" ? "⌘C" : "Ctrl+C" })}
        </Text>
      </If>
    </View>
  );
}

type ApiFailure = CredentialIssue | "external.portUnavailable" | "external.invalid" | "external.startFailed" | "external.stopFailed";

function externalError(error: unknown): ApiFailure {
  const credential = credentialIssue(error);
  if (credential) return credential;
  switch (error instanceof Error ? error.message : error) {
    case "external port unavailable": return "external.portUnavailable";
    case "invalid external settings": return "external.invalid";
    default: return "external.startFailed";
  }
}

function sameExternalState(left: ExternalApiState, right: ExternalApiState) {
  return left.enabled === right.enabled
    && left.running === right.running
    && left.stopping === right.stopping
    && left.configuredPort === right.configuredPort
    && (left.listeningPort ?? null) === (right.listeningPort ?? null)
    && left.hasApiKey === right.hasApiKey
    && (left.error ?? null) === (right.error ?? null);
}

function ApiDialog(props: ExternalProps & { initial: ExternalApiState; close: () => void }) {
  const toast = useToast();
  const initial = props.initial;
  const baseline = signal(initial);
  const reconfiguring = initial.enabled || initial.running;
  const title = () => t(reconfiguring ? "external.configureQuestion" : "external.startQuestion");
  const port = signal(initial.configuredPort > 0 ? String(initial.configuredPort) : "");
  const key = signal("");
  const submitting = signal(false);
  const expired = signal(false);
  const failure = signal<ApiFailure>();
  const changed = () => !sameExternalState(props.current, baseline());
  const invalidPort = () => !!port() && (!/^[1-9][0-9]{3,4}$/.test(port()) || Number(port()) < 1024 || Number(port()) > 65535);
  const validKeyPattern = () => /^[A-Za-z0-9_-]{32,128}$/.test(key());
  const invalidKey = () => !!key() && !validKeyPattern();
  const keySatisfied = () => key() === "" ? baseline().hasApiKey : validKeyPattern();
  const readOnly = () => submitting() || expired();
  const disabled = () => readOnly() || changed() || props.actions.blocked() || props.current.stopping || invalidPort() || !keySatisfied();
  const issue = (): ApiFailure | "external.expired" | undefined => expired() ? "external.expired" : failure();
  const confirmLabel = () => submitting() ? t("external.starting") : t(reconfiguring ? "external.confirmConfigure" : "external.confirmStart");
  const keyHint = () => baseline().hasApiKey ? t("external.keepKeyHint") : t("external.keyHint");
  let active = true;
  let awaitingFailureSync = false;
  cleanup(() => {
    active = false;
    key.set("");
    toast.clear("external-dialog");
  });
  effect(() => {
    const message = issue();
    if (!message) {
      toast.clear("external-dialog");
      return;
    }
    toast.show({
      id: "external-dialog",
      testID: "external-error",
      tone: "error",
      message: () => t(message),
      timeout: expired() ? null : DEFAULT_TOAST_TIMEOUT,
    });
  });
  effect(() => {
    if (submitting()) return;
    if (!changed()) {
      if (!props.actions.blocked()) awaitingFailureSync = false;
      return;
    }
    if ((failure() || awaitingFailureSync) && !props.current.running && !(baseline().enabled && !props.current.enabled)) {
      awaitingFailureSync = false;
      baseline.set(props.current);
      return;
    }
    expired.set(true);
    key.set("");
  });

  function cancel() {
    if (active && !submitting()) props.close();
  }

  function inputKey(event: { key: string }) {
    if (event.key === "Escape") cancel();
  }

  async function confirm() {
    if (!active || disabled()) return;
    submitting.set(true);
    failure.set(undefined);
    awaitingFailureSync = false;
    try {
      const targetPort = port() ? Number(port()) : 0;
      const submittedKey = key();
      key.set("");
      const accepted = await props.actions.configure(targetPort, submittedKey);
      if (!active) return;
      if (accepted) props.close();
      else expired.set(true);
    } catch (error) {
      if (!active) return;
      key.set("");
      if (!sameExternalState(props.current, baseline())) {
        if (!props.current.running && !(baseline().enabled && !props.current.enabled)) {
          baseline.set(props.current);
        }
      } else {
        awaitingFailureSync = true;
      }
      failure.set(externalError(error));
    } finally {
      if (active) submitting.set(false);
    }
  }

  return (
    <Dialog testID="external-dialog" role="alertdialog" accessibilityLabel={title()}
      accessibilityDescription={t("external.disclosure")} animation="fade" backdropClass="bg-black/45"
      closeOnEscape={!submitting()} closeOnBackdropPress={false} closeOnSwipe={false} onOpenChange={cancel}
      class="m-auto w-[90%] max-w-[620px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View selectable class="border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{title()}</Text>
      </View>
      <View selectable class="gap-3 px-[18px] py-4">
        <Text testID="external-disclosure" role="text" class="text-[13px] font-medium text-foreground">{t("external.disclosure")}</Text>
        <View class="gap-1">
          <Text class="text-xs font-medium text-foreground">{t("external.port")}</Text>
          <Input testID="external-port" autoFocus keyboardType="number-pad" autoComplete="off" autoCorrect={false} autoCapitalize="none"
            value={port()} placeholder={t("external.automatic")} accessibilityLabel={t("external.port")} accessibilityHint={t("external.portHint")}
            accessibilityState={{ invalid: invalidPort() }} disabled={readOnly()} class={fieldClass} onKeyPress={inputKey}
            onChange={({ value }) => { port.set(value); failure.set(undefined); }} />
          <Text class={invalidPort() ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{t("external.portHint")}</Text>
        </View>
        <View class="gap-1">
          <Text class="text-xs font-medium text-foreground">{t("external.key")}</Text>
          <Input testID="external-key" masked autoComplete="off" autoCorrect={false} autoCapitalize="none"
            value={key()} placeholder={baseline().hasApiKey ? t("external.keepKey") : undefined}
            accessibilityLabel={t("external.key")} accessibilityHint={keyHint()}
            accessibilityState={{ invalid: invalidKey() }} disabled={readOnly()} class={fieldClass} onKeyPress={inputKey}
            onChange={({ value }) => { key.set(value); failure.set(undefined); }} />
          <Text class={invalidKey() ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{keyHint()}</Text>
        </View>
        <Text testID="external-lifetime" role="text" class="text-xs text-muted-foreground">{t("external.lifetime")}</Text>
      </View>
      <View class="flex-row justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button testID="external-cancel" disabled={submitting()} onPress={cancel} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="external-start" accessibilityLabel={confirmLabel()}
          disabled={disabled()} busy={submitting()} onPress={confirm}
          class="h-8 shrink-0 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{confirmLabel()}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}

export function ExternalApi(props: ExternalProps) {
  const toast = useToast();
  const dialog = signal<ExternalApiState>();
  const stopFailed = signal(false);
  const active = () => props.current.enabled || props.current.running;
  const status = () => props.actions.pending()
    ?? (props.current.stopping ? "stopping"
      : props.current.running ? "running"
      : (props.current.enabled || props.current.error) ? "failed"
      : "inactive");
  const configureBlocked = () => props.actions.blocked() || props.current.stopping || !!dialog();
  const stopBlocked = () => props.actions.stopBlocked() || props.current.stopping || !!dialog();
  const cardError = (): ApiFailure | undefined => {
    if (stopFailed()) return "external.stopFailed";
    if (props.current.error) return externalError(props.current.error);
  };

  effect(() => {
    if (!active() && !props.current.stopping) stopFailed.set(false);
  });

  effect(() => {
    const message = dialog() ? undefined : cardError();
    if (!message) {
      toast.clear("external-card");
      return;
    }
    toast.show({
      id: "external-card",
      testID: "external-card-error",
      tone: "error",
      message: () => t(message),
      timeout: props.current.error ? null : DEFAULT_TOAST_TIMEOUT,
    });
  });

  cleanup(() => toast.clear("external-card"));

  function openConfigure() {
    if (configureBlocked()) return;
    stopFailed.set(false);
    dialog.set({ ...props.current });
  }

  async function stop() {
    if (stopBlocked() || !active()) return;
    stopFailed.set(false);
    try {
      await props.actions.stop();
    } catch {
      stopFailed.set(true);
    }
  }

  return (
    <View testID="external-card" class="rounded-[14px] border border-border bg-card">
      <View selectable class="h-11 flex-row items-center justify-between gap-3 rounded-t-[14px] border-b border-border bg-muted/50 px-[18px]">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("external.title")}</Text>
        <Text testID="external-state" role="text" accessibilityLiveRegion="polite"
          class={status() === "running" ? "text-xs font-medium text-primary" : status() === "failed" ? "text-xs font-medium text-destructive" : "text-xs text-muted-foreground"}>
          {t(`external.${status()}`)}
        </Text>
      </View>
      <View class="flex-row items-center gap-3 px-[18px] py-3.5">
        <View class="min-w-0 flex-1 gap-1">
          <If when={props.current.running && props.current.listeningPort ? props.current.listeningPort : undefined}
            else={<View selectable><Text class="text-[13px] text-foreground">{t("external.scope")}</Text></View>}>
            {port => <ApiAddress port={port()} disabled={stopBlocked()} />}
          </If>
          <View selectable>
            <Text testID="external-routes" role="text" class="text-xs text-muted-foreground">{t("external.routes")}</Text>
          </View>
        </View>
        <If when={active()} else={
          <Button testID="external-open" hasPopup disabled={configureBlocked()} onPress={openConfigure}
            accessibilityLabel={t("external.open")} class={buttonClass}>
            <Text class="text-xs font-medium text-foreground">{t("external.open")}</Text>
          </Button>
        }>
          <View class="shrink-0 flex-row items-center gap-2">
            <Button testID="external-configure" hasPopup disabled={configureBlocked()} onPress={openConfigure}
              accessibilityLabel={t("external.configure")} class={buttonClass}>
              <Text class="text-xs font-medium text-foreground">{t("external.configure")}</Text>
            </Button>
            <Button testID="external-stop" disabled={stopBlocked()} busy={props.actions.pending() === "stopping" || props.current.stopping}
              onPress={() => void stop()} accessibilityLabel={t("external.stop")} class={buttonClass}>
              <Text class="text-xs font-medium text-foreground">{t("external.stop")}</Text>
            </Button>
          </View>
        </If>
      </View>
      <If when={dialog()}>
        {initial => <ApiDialog initial={initial()} current={props.current} actions={props.actions} close={() => dialog.set(undefined)} />}
      </If>
    </View>
  );
}
