import type { AgentsWindowPatchState, HarnessState } from "cursor-byok/native";
import type { AdvancedGateway, TakeoverDiagnostic } from "../shell/GatewayTypes";
import { cleanup, effect, platform, Scroll, signal, Text, untracked, View, type JSX, type ViewRef } from "nsh";
import { Button, Dialog } from "nsh/base";
import { t } from "nsh/i18n";
import { scrollbar } from "../ui/Scrollbar";
import { ToastViewport } from "../ui/Toast";

type DiagTone = "ok" | "warn" | "fail" | "muted";

interface DiagAction {
  testID: string;
  label: string;
  disabled?: boolean;
  primary?: boolean;
  onPress: () => void;
}

export function caStateLabel(caState: string) {
  switch (caState) {
    case "ready": return t("cursorProxy.caReady");
    case "untrusted": return t("cursorProxy.caUntrusted");
    case "invalid": return t("cursorProxy.caInvalid");
    default: return t("cursorProxy.caMissing");
  }
}

function dotToneClass(tone: DiagTone) {
  switch (tone) {
    case "ok": return "bg-primary";
    case "fail": return "bg-destructive";
    case "warn": return "bg-chart-output";
    default: return "bg-muted-foreground/50";
  }
}

function textToneClass(tone: DiagTone) {
  switch (tone) {
    case "ok": return "text-primary";
    case "fail": return "text-destructive";
    case "warn": return "text-chart-output";
    default: return "text-muted-foreground";
  }
}

function summaryBadgeClass(tone: "ok" | "warn" | "fail") {
  switch (tone) {
    case "ok": return "border-primary/25 bg-accent";
    case "warn": return "border-chart-output/30 bg-chart-output/10";
    case "fail": return "border-destructive/30 bg-destructive/10";
  }
}

function DiagSelectableCommand(props: { command: string; disabled: boolean }) {
  const selected = signal(false);
  let area: ViewRef;
  return (
    <View class="gap-1.5 rounded-lg border border-border bg-muted/50 px-2.5 py-2">
      <View selectable ref={view => { area = view; }} onSelectionChange={({ text }) => selected.set(text === props.command)}>
        <Text testID="cursor-diag-agents-cmd" accessibilityLabel={props.command} class="font-mono text-[11px] text-foreground">
          {props.command}
        </Text>
      </View>
      <View style={{ userSelect: "none" }} class="flex-row flex-wrap items-center gap-2">
        <Button
          testID="cursor-diag-agents-cmd-copy"
          accessibilityLabel={t("cursorProxy.selectCommand")}
          selected={selected()}
          disabled={props.disabled}
          onPress={() => { if (!props.disabled) area.selectAll(); }}
          class={`h-6 cursor-pointer justify-center rounded-md px-2 transition-colors duration-150 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
            selected() ? "bg-accent" : "hover:bg-foreground/[0.10] active:bg-foreground/[0.16]"
          }`}
        >
          <Text class="text-[11px] font-medium text-primary">{t("cursorProxy.selectCommand")}</Text>
        </Button>
        <If when={selected()}>
          <Text testID="cursor-diag-agents-cmd-hint" role="text" accessibilityLiveRegion="polite" class="text-[11px] text-muted-foreground">
            {t("cursorProxy.commandShortcut", { shortcut: platform.os === "macos" ? "⌘C" : "Ctrl+C" })}
          </Text>
        </If>
      </View>
    </View>
  );
}

function DiagnosticRow(props: {
  id: string;
  label: string;
  value: string;
  tone: DiagTone;
  detail?: string | null;
  detailMono?: boolean;
  detailClass?: string;
  action?: DiagAction | null;
  children?: JSX.Element;
}) {
  return (
    <View testID={`cursor-diag-${props.id}`} class="flex-row items-start gap-2.5 px-3.5 py-2.5">
      <View class={`mt-1.5 size-2 shrink-0 rounded-full ${dotToneClass(props.tone)}`} />
      <View class="min-w-0 flex-1 gap-1.5">
        <View class="flex-row items-center justify-between gap-3">
          <View selectable class="min-w-0 flex-1">
            <Text class="text-xs font-medium text-foreground">{props.label}</Text>
          </View>
          <View class="shrink-0 flex-row items-center gap-2">
            <View selectable>
              <Text testID={`cursor-diag-${props.id}-status`} class={`text-xs font-medium tabular-nums ${textToneClass(props.tone)}`}>
                {props.value}
              </Text>
            </View>
            <If when={props.action}>
              {action => (
                <Button
                  testID={action().testID}
                  style={{ userSelect: "none" }}
                  disabled={action().disabled}
                  accessibilityLabel={action().label}
                  onPress={action().onPress}
                  class={action().primary
                    ? "h-6 shrink-0 cursor-pointer justify-center rounded-md bg-action px-2.5 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                    : "h-6 shrink-0 cursor-pointer justify-center rounded-md border border-border bg-card px-2 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"}
                >
                  <Text class={action().primary ? "text-[11px] font-medium text-primary-foreground" : "text-[11px] font-medium text-foreground"}>
                    {action().label}
                  </Text>
                </Button>
              )}
            </If>
          </View>
        </View>
        <If when={props.detail}>
          {detail => (
            <View selectable>
              <Text
                testID={`cursor-diag-${props.id}-detail`}
                class={props.detailClass ?? (props.detailMono
                  ? "font-mono text-[11px] text-muted-foreground"
                  : "text-xs text-muted-foreground")}
              >
                {detail()}
              </Text>
            </View>
          )}
        </If>
        {props.children}
      </View>
    </View>
  );
}

export function TakeoverDiagnosticDialog(props: {
  diagnostic: TakeoverDiagnostic;
  checkedAt: string;
  blocked: boolean;
  diagnosing: boolean;
  recheck: () => Promise<void> | void;
  close: () => void;
  advanced?: AdvancedGateway;
  onMutated?: () => void;
  openModelsTab?: () => void;
}) {
  const d = () => props.diagnostic;
  let mounted = true;
  cleanup(() => { mounted = false; });

  const agentsBusy = signal(false);
  const agentsBusyKind = signal<"enable" | "update" | "run" | null>(null);
  const agentsGuidance = signal<HarnessState["agentsWindow"] | null>(null);
  const agentsRestartHint = signal(false);
  const agentsError = signal<"cursorProxy.diagAgentsCaRequired" | "cursorProxy.diagAgentsEnableFailed" | null>(null);

  let guidanceEpoch = 0;
  let prevAgentsState: AgentsWindowPatchState | undefined;
  let prevCaState: string | undefined;
  effect(() => {
    const state = d().agentsWindowState;
    const caState = d().caState;
    const previousState = prevAgentsState;
    const previousCaState = prevCaState;
    prevAgentsState = state;
    prevCaState = caState;
    untracked(() => {
      if (state === "enabled") {
        const hadPendingApply = agentsGuidance()?.pendingAction === "apply";
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsError.set(null);
        if (hadPendingApply && previousState !== undefined && previousState !== "enabled") {
          agentsRestartHint.set(true);
        }
        return;
      }
      agentsRestartHint.set(false);
      if (caState !== "ready") {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsError.set(null);
        return;
      }
      if (previousCaState !== undefined && previousCaState !== "ready") {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsError.set(null);
      }
      if (state === "notFound" || state === "unreadable" || state === "overwritten") {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsError.set(null);
      }
    });
  });

  const visibleApplyGuidance = () => {
    if (d().caState !== "ready") return null;
    const state = d().agentsWindowState;
    if (state !== "disabled" && state !== "outdated") return null;
    const guidance = agentsGuidance();
    return guidance?.pendingAction === "apply" ? guidance : null;
  };

  async function runEnableAgents(mode: "enable" | "update") {
    const state = d().agentsWindowState;
    if (
      !props.advanced
      || props.blocked
      || props.diagnosing
      || agentsBusy()
      || d().caState !== "ready"
      || (state !== "disabled" && state !== "outdated")
    ) return;
    const epoch = guidanceEpoch;
    agentsBusy.set(true);
    agentsBusyKind.set(mode);
    agentsError.set(null);
    try {
      const next = await props.advanced.setAgentsWindowEnabled(true);
      if (!mounted) return;
      const aw = next.agentsWindow;
      props.onMutated?.();
      if (aw.state === "enabled" && !aw.pendingAction) {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsRestartHint.set(true);
        await props.recheck();
      } else if (aw.pendingAction === "apply") {
        agentsRestartHint.set(false);
        if (epoch !== guidanceEpoch || next.ca !== "ready" || d().caState !== "ready") {
          guidanceEpoch++;
          agentsGuidance.set(null);
          if (next.ca !== "ready") {
            agentsError.set("cursorProxy.diagAgentsCaRequired");
            await props.recheck();
          }
        } else {
          agentsGuidance.set(aw);
        }
      } else {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsRestartHint.set(false);
        agentsError.set(
          next.ca !== "ready"
            ? "cursorProxy.diagAgentsCaRequired"
            : "cursorProxy.diagAgentsEnableFailed",
        );
        await props.recheck();
      }
    } catch (error) {
      if (!mounted) return;
      const message = error instanceof Error ? error.message : String(error ?? "");
      if (message.toLowerCase().includes("trust the local ca")) {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsRestartHint.set(false);
        agentsError.set("cursorProxy.diagAgentsCaRequired");
        await props.recheck();
      } else if (epoch === guidanceEpoch && d().caState === "ready") {
        agentsError.set("cursorProxy.diagAgentsEnableFailed");
      }
    } finally {
      if (mounted) {
        agentsBusy.set(false);
        agentsBusyKind.set(null);
      }
    }
  }

  async function runTerminalAgents() {
    if (
      !props.advanced
      || props.blocked
      || props.diagnosing
      || agentsBusy()
      || d().caState !== "ready"
      || agentsGuidance()?.pendingAction !== "apply"
    ) return;
    const epoch = guidanceEpoch;
    agentsBusy.set(true);
    agentsBusyKind.set("run");
    agentsError.set(null);
    try {
      const next = await props.advanced.runAgentsWindowCommand();
      if (!mounted) return;
      const aw = next.agentsWindow;
      props.onMutated?.();
      if (aw.state === "enabled" && !aw.pendingAction) {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsRestartHint.set(true);
        await props.recheck();
      } else if (aw.pendingAction === "apply") {
        agentsRestartHint.set(false);
        if (epoch !== guidanceEpoch || next.ca !== "ready" || d().caState !== "ready") {
          guidanceEpoch++;
          agentsGuidance.set(null);
          if (next.ca !== "ready") {
            agentsError.set("cursorProxy.diagAgentsCaRequired");
            await props.recheck();
          }
        } else {
          agentsGuidance.set(aw);
          agentsError.set("cursorProxy.diagAgentsEnableFailed");
        }
      } else {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsRestartHint.set(false);
        agentsError.set(
          next.ca !== "ready"
            ? "cursorProxy.diagAgentsCaRequired"
            : "cursorProxy.diagAgentsEnableFailed",
        );
        await props.recheck();
      }
    } catch (error) {
      if (!mounted) return;
      const message = error instanceof Error ? error.message : String(error ?? "");
      if (message.toLowerCase().includes("trust the local ca")) {
        guidanceEpoch++;
        agentsGuidance.set(null);
        agentsRestartHint.set(false);
        agentsError.set("cursorProxy.diagAgentsCaRequired");
        await props.recheck();
      } else if (epoch === guidanceEpoch && d().caState === "ready") {
        agentsError.set("cursorProxy.diagAgentsEnableFailed");
      }
    } finally {
      if (mounted) {
        agentsBusy.set(false);
        agentsBusyKind.set(null);
      }
    }
  }

  async function openAppManagement() {
    if (
      !props.advanced
      || props.blocked
      || props.diagnosing
      || agentsBusy()
      || d().caState !== "ready"
      || agentsGuidance()?.pendingAction !== "apply"
    ) return;
    const epoch = guidanceEpoch;
    agentsError.set(null);
    try {
      await props.advanced.openAppManagementSettings();
    } catch {
      if (mounted && epoch === guidanceEpoch && d().caState === "ready") {
        agentsError.set("cursorProxy.diagAgentsEnableFailed");
      }
    }
  }

  const coreTones = (): DiagTone[] => [
    d().caState === "ready" ? "ok" : "fail",
    d().settingsApplied ? "ok" : "warn",
    d().proxyRunning ? "ok" : "fail",
    d().proxyRoundtripOk ? "ok" : "fail",
    d().backendAttached ? "ok" : "fail",
    d().observedRequests > 0 ? "ok" : "warn",
  ];

  const summary = () => {
    const tones = coreTones();
    const failCount = tones.filter(tone => tone === "fail").length;
    const warnCount = tones.filter(tone => tone === "warn").length;
    if (failCount > 0) {
      return {
        tone: "fail" as const,
        badge: failCount === 1
          ? t("cursorProxy.diagSummaryFailOne")
          : t("cursorProxy.diagSummaryFail", { count: String(failCount) }),
        hint: t("cursorProxy.diagSummaryFailHint"),
      };
    }
    if (d().agentsWindowState === "overwritten") {
      return {
        tone: "warn" as const,
        badge: t("cursorProxy.diagSummaryAgentsOverwritten"),
        hint: warnCount > 0
          ? t("cursorProxy.diagSummaryWarnAndAgentsOverwrittenHint")
          : t("cursorProxy.diagSummaryAgentsOverwrittenHint"),
      };
    }
    if (warnCount > 0) {
      return {
        tone: "warn" as const,
        badge: t("cursorProxy.diagSummaryWarn"),
        hint: t("cursorProxy.diagSummaryWarnHint"),
      };
    }
    return {
      tone: "ok" as const,
      badge: t("cursorProxy.diagSummaryOk", { ms: String(d().proxyRoundtripMs ?? 0) }),
      hint: t("cursorProxy.diagSummaryOkHint"),
    };
  };

  const agentsTone = (): DiagTone => {
    switch (d().agentsWindowState) {
      case "enabled": return "ok";
      case "notFound": return "muted";
      case "unreadable": return "fail";
      case "overwritten":
      case "disabled":
      case "outdated":
        return "warn";
    }
  };

  const agentsValue = () => {
    switch (d().agentsWindowState) {
      case "enabled": return t("cursorProxy.diagPass");
      case "notFound": return t("cursorProxy.diagOptional");
      case "outdated": return t("advanced.agentsWindowOutdated");
      case "overwritten": return t("advanced.agentsWindowOverwritten");
      case "unreadable": return t("advanced.agentsWindowUnreadable");
      case "disabled": return t("cursorProxy.diagWarn");
    }
  };

  const agentsAction = (): DiagAction | null => {
    const state = d().agentsWindowState;
    if (state === "overwritten") {
      if (!props.openModelsTab) return null;
      return {
        testID: "cursor-diag-agents-action",
        label: t("cursorProxy.diagAgentsReenableAction"),
        primary: true,
        disabled: props.blocked || props.diagnosing || agentsBusy(),
        onPress: () => {
          props.close();
          props.openModelsTab?.();
        },
      };
    }
    if (!props.advanced || (state !== "disabled" && state !== "outdated")) return null;
    const mode = state === "outdated" ? "update" : "enable";
    const label = agentsBusy()
      ? (agentsBusyKind() === "update" || (agentsBusyKind() === "run" && state === "outdated")
          ? t("cursorProxy.diagAgentsUpdating")
          : t("cursorProxy.diagAgentsEnabling"))
      : (state === "outdated" ? t("cursorProxy.diagAgentsUpdateAction") : t("cursorProxy.diagAgentsEnableAction"));
    return {
      testID: "cursor-diag-agents-action",
      label,
      primary: true,
      disabled: props.blocked || props.diagnosing || agentsBusy() || d().caState !== "ready",
      onPress: () => void runEnableAgents(mode),
    };
  };

  const agentsRetryLabel = () =>
    d().agentsWindowState === "outdated"
      ? t("cursorProxy.diagAgentsRetryUpdateAction")
      : t("cursorProxy.diagAgentsRetryAction");

  const agentsDetail = () => {
    const state = d().agentsWindowState;
    if (state === "overwritten") return t("cursorProxy.diagAgentsHookOverwritten");
    if ((state === "disabled" || state === "outdated") && d().caState !== "ready") {
      return t("cursorProxy.diagAgentsCaRequired");
    }
    if (state === "outdated") return t("cursorProxy.diagAgentsHookOutdated");
    if (state === "disabled") return t("cursorProxy.diagAgentsHookPending");
    return null;
  };

  return (
    <Dialog
      testID="cursor-takeover-diagnostic"
      backdropTestID="cursor-takeover-diagnostic-backdrop"
      accessibilityLabel={t("cursorProxy.diagTitle")}
      animation="fade"
      backdropClass="bg-black/45"
      closeOnEscape
      closeOnBackdropPress
      onOpenChange={({ open }) => { if (!open) props.close(); }}
      class="m-auto h-[90%] max-h-[540px] w-[90%] max-w-[540px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View selectable class="shrink-0 gap-1.5 border-b border-border bg-muted/50 px-5 py-3.5">
        <View class="flex-row items-center justify-between gap-3">
          <Text testID="cursor-diag-title" role="header" class="min-w-0 flex-1 text-sm font-semibold text-foreground">
            {t("cursorProxy.diagTitle")}
          </Text>
          <View
            testID="cursor-diag-summary"
            class={`shrink-0 flex-row items-center gap-1.5 rounded-full border px-2.5 py-0.5 ${summaryBadgeClass(summary().tone)}`}
          >
            <View class={`size-1.5 shrink-0 rounded-full ${dotToneClass(summary().tone)}`} />
            <Text class={`text-xs font-medium tabular-nums ${textToneClass(summary().tone)}`}>
              {summary().badge}
            </Text>
          </View>
        </View>
        <Text testID="cursor-diag-summary-hint" class="text-xs text-muted-foreground">
          {summary().hint}
        </Text>
      </View>

      <Scroll
        testID="cursor-diag-scroll"
        scrollbar={scrollbar(t("cursorProxy.diagTitle"))}
        class="min-h-0 flex-1"
        contentClass="gap-3.5 px-5 py-4"
      >
        <View selectable class="gap-1.5">
          <Text class="px-0.5 text-[11px] font-medium text-muted-foreground">
            {t("cursorProxy.diagSectionCore")}
          </Text>
          <View class="overflow-hidden rounded-xl border border-border bg-muted/30">
            <DiagnosticRow
              id="ca"
              label={t("cursorProxy.diagCa")}
              value={caStateLabel(d().caState)}
              tone={d().caState === "ready" ? "ok" : "fail"}
            />
            <View class="h-px bg-border" />
            <DiagnosticRow
              id="settings"
              label={t("cursorProxy.diagSettings")}
              value={t(d().settingsApplied ? "cursorProxy.settingsApplied" : "cursorProxy.settingsPending")}
              tone={d().settingsApplied ? "ok" : "warn"}
            />
            <View class="h-px bg-border" />
            <DiagnosticRow
              id="proxy"
              label={t("cursorProxy.diagProxy")}
              value={d().proxyRunning ? t("cursorProxy.diagPass") : t("cursorProxy.diagFail")}
              tone={d().proxyRunning ? "ok" : "fail"}
              detail={d().proxyUrl}
              detailMono
            />
            <View class="h-px bg-border" />
            <DiagnosticRow
              id="roundtrip"
              label={t("cursorProxy.diagRoundtrip")}
              value={d().proxyRoundtripOk
                ? t("cursorProxy.diagRoundtripOk", { ms: String(d().proxyRoundtripMs ?? 0) })
                : t("cursorProxy.diagFail")}
              tone={d().proxyRoundtripOk ? "ok" : "fail"}
              detail={d().proxyRoundtripOk || !d().proxyRunning || !d().backendAttached ? null : d().proxyRoundtripError}
              detailMono
            />
            <View class="h-px bg-border" />
            <DiagnosticRow
              id="backend"
              label={t("cursorProxy.diagBackend")}
              value={d().backendAttached ? t("cursorProxy.diagPass") : t("cursorProxy.diagFail")}
              tone={d().backendAttached ? "ok" : "fail"}
            />
            <View class="h-px bg-border" />
            <DiagnosticRow
              id="traffic"
              label={t("cursorProxy.diagTraffic")}
              value={d().observedRequests > 0
                ? t("cursorProxy.diagTrafficCount", { count: String(d().observedRequests) })
                : t("cursorProxy.diagWarn")}
              tone={d().observedRequests > 0 ? "ok" : "warn"}
              detail={d().observedRequests > 0 ? d().lastObservedPath : t("cursorProxy.diagTrafficEmpty")}
              detailMono={d().observedRequests > 0}
            />
          </View>
        </View>

        <View class="gap-1.5">
          <View selectable>
            <Text class="px-0.5 text-[11px] font-medium text-muted-foreground">
              {t("cursorProxy.diagSectionOptional")}
            </Text>
          </View>
          <View
            testID="cursor-diag-agents-window-card"
            class={d().agentsWindowState === "overwritten"
              ? "overflow-hidden rounded-xl border border-chart-output/50 bg-chart-output/10"
              : "overflow-hidden rounded-xl border border-border bg-muted/30"}
          >
            <DiagnosticRow
              id="agents-window"
              label={t("cursorProxy.diagAgentsWindow")}
              value={agentsValue()}
              tone={agentsTone()}
              detail={agentsDetail()}
              detailClass={d().agentsWindowState === "overwritten" ? "text-xs font-medium text-foreground" : undefined}
              action={agentsAction()}
            >
              <If when={agentsRestartHint() && d().agentsWindowState === "enabled"}>
                <View testID="cursor-diag-agents-restart-hint" class="rounded-lg border border-primary/25 bg-accent/60 px-2.5 py-2">
                  <Text role="text" accessibilityLiveRegion="polite" class="text-xs font-medium text-primary">
                    {t("cursorProxy.diagAgentsRestartHint")}
                  </Text>
                </View>
              </If>
              <If when={agentsError()}>
                {key => (
                  <Text testID="cursor-diag-agents-error" role="alert" class="text-xs font-medium text-destructive">
                    {t(key())}
                  </Text>
                )}
              </If>
              <If when={visibleApplyGuidance()}>
                {guidance => (
                  <View testID="cursor-diag-agents-guidance" class="gap-2 rounded-lg border border-border bg-card p-2.5">
                    <Text testID="cursor-diag-agents-guidance-text" class="text-xs text-muted-foreground">
                      {t(guidance().canOpenAppManagement
                        ? "cursorProxy.diagAgentsMacosGuidance"
                        : "cursorProxy.diagAgentsTerminalGuidance", { action: agentsRetryLabel() })}
                    </Text>
                    <If when={guidance().manualCommand}>
                      {command => (
                        <DiagSelectableCommand
                          command={command()}
                          disabled={props.blocked || props.diagnosing || agentsBusy() || d().caState !== "ready"}
                        />
                      )}
                    </If>
                    <View style={{ userSelect: "none" }} class="flex-row flex-wrap items-center gap-2">
                      <If when={guidance().canOpenAppManagement}>
                        <Button
                          testID="cursor-diag-agents-app-mgmt"
                          disabled={props.blocked || props.diagnosing || agentsBusy() || d().caState !== "ready"}
                          accessibilityLabel={t("advanced.openAppManagement")}
                          onPress={() => void openAppManagement()}
                          class="h-7 shrink-0 cursor-pointer justify-center rounded-md border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                        >
                          <Text class="text-xs font-medium text-foreground">{t("advanced.openAppManagement")}</Text>
                        </Button>
                      </If>
                      <If when={guidance().canRunInTerminal}>
                        <Button
                          testID="cursor-diag-agents-run"
                          disabled={props.blocked || props.diagnosing || agentsBusy() || d().caState !== "ready"}
                          accessibilityLabel={t("advanced.runInTerminal")}
                          onPress={() => void runTerminalAgents()}
                          class="h-7 shrink-0 cursor-pointer justify-center rounded-md bg-action px-2.5 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                        >
                          <Text class="text-xs font-medium text-primary-foreground">{t("advanced.runInTerminal")}</Text>
                        </Button>
                      </If>
                      <Button
                        testID="cursor-diag-agents-retry"
                        disabled={props.blocked || props.diagnosing || agentsBusy() || d().caState !== "ready"}
                        accessibilityLabel={agentsRetryLabel()}
                        onPress={() => void runEnableAgents(d().agentsWindowState === "outdated" ? "update" : "enable")}
                        class="h-7 shrink-0 cursor-pointer justify-center rounded-md border border-border bg-card px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                      >
                        <Text class="text-xs font-medium text-foreground">
                          {agentsRetryLabel()}
                        </Text>
                      </Button>
                    </View>
                  </View>
                )}
              </If>
              <If when={props.openModelsTab && d().agentsWindowState !== "notFound" && d().agentsWindowState !== "overwritten"}>
                <View style={{ userSelect: "none" }} class="flex-row items-center">
                  <Button
                    testID="cursor-diag-agents-advanced"
                    accessibilityLabel={t("cursorProxy.diagAgentsAdvancedAction")}
                    onPress={() => {
                      props.close();
                      props.openModelsTab?.();
                    }}
                    class="h-6 cursor-pointer justify-center rounded-md px-1.5 transition-colors duration-150 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] focus-visible:ring-2 focus-visible:ring-primary"
                  >
                    <Text class="text-[11px] font-medium text-primary">{t("cursorProxy.diagAgentsAdvancedAction")}</Text>
                  </Button>
                </View>
              </If>
            </DiagnosticRow>
          </View>
        </View>
      </Scroll>

      <View class="shrink-0 flex-row items-center justify-between gap-3 border-t border-border px-5 py-3">
        <Text testID="cursor-diag-checked-at" class="text-xs tabular-nums text-muted-foreground">
          {t("cursorProxy.diagCheckedAt", { time: props.checkedAt })}
        </Text>
        <View style={{ userSelect: "none" }} class="flex-row items-center gap-2">
          <Button
            testID="cursor-takeover-recheck"
            disabled={props.blocked || props.diagnosing || agentsBusy()}
            accessibilityLabel={props.diagnosing ? t("cursorProxy.diagnosing") : t("cursorProxy.diagRecheck")}
            onPress={() => void props.recheck()}
            class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-[13px] font-medium text-foreground">
              {props.diagnosing ? t("cursorProxy.diagnosing") : t("cursorProxy.diagRecheck")}
            </Text>
          </Button>
          <Button
            testID="cursor-takeover-close"
            accessibilityLabel={t("cursorProxy.diagClose")}
            onPress={props.close}
            class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-3.5 transition-opacity duration-150 hover:opacity-90 active:opacity-75 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-[13px] font-medium text-primary-foreground">{t("cursorProxy.diagClose")}</Text>
          </Button>
        </View>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}
