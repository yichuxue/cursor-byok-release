import type { TakeoverDiagnostic } from "../shell/GatewayTypes";
import { Scroll, Text, View } from "nsh";
import { Button, Dialog } from "nsh/base";
import { t } from "nsh/i18n";
import { scrollbar } from "../ui/Scrollbar";
import { ToastViewport } from "../ui/Toast";

type DiagTone = "ok" | "warn" | "fail" | "muted";

interface DiagAction {
  testID: string;
  label: string;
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

function DiagnosticRow(props: {
  id: string;
  label: string;
  value: string;
  tone: DiagTone;
  detail?: string | null;
  detailMono?: boolean;
  action?: DiagAction | null;
}) {
  return (
    <View testID={`cursor-diag-${props.id}`} class="flex-row items-start gap-2.5 px-3.5 py-2.5">
      <View class={`mt-1.5 size-2 shrink-0 rounded-full ${dotToneClass(props.tone)}`} />
      <View class="min-w-0 flex-1 gap-1">
        <View class="flex-row items-center justify-between gap-3">
          <Text class="min-w-0 flex-1 text-xs font-medium text-foreground">{props.label}</Text>
          <View class="shrink-0 flex-row items-center gap-2">
            <Text testID={`cursor-diag-${props.id}-status`} class={`text-xs font-medium tabular-nums ${textToneClass(props.tone)}`}>
              {props.value}
            </Text>
            <If when={props.action}>
              {action => (
                <Button
                  testID={action().testID}
                  style={{ userSelect: "none" }}
                  accessibilityLabel={action().label}
                  onPress={action().onPress}
                  class="h-6 shrink-0 cursor-pointer justify-center rounded-md border border-border bg-card px-2 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] focus-visible:ring-2 focus-visible:ring-primary"
                >
                  <Text class="text-[11px] font-medium text-foreground">{action().label}</Text>
                </Button>
              )}
            </If>
          </View>
        </View>
        <If when={props.detail}>
          {detail => (
            <Text
              testID={`cursor-diag-${props.id}-detail`}
              class={props.detailMono
                ? "font-mono text-[11px] text-muted-foreground"
                : "text-xs text-muted-foreground"}
            >
              {detail()}
            </Text>
          )}
        </If>
      </View>
    </View>
  );
}

export function TakeoverDiagnosticDialog(props: {
  diagnostic: TakeoverDiagnostic;
  checkedAt: string;
  blocked: boolean;
  diagnosing: boolean;
  recheck: () => void;
  close: () => void;
  openModelsTab?: () => void;
}) {
  const d = () => props.diagnostic;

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
      case "unreadable": return t("advanced.agentsWindowUnreadable");
      case "disabled": return t("cursorProxy.diagWarn");
    }
  };

  const agentsAction = (): DiagAction | null => {
    const state = d().agentsWindowState;
    if (!props.openModelsTab || (state !== "disabled" && state !== "outdated")) return null;
    return {
      testID: "cursor-diag-agents-action",
      label: state === "outdated" ? t("cursorProxy.diagAgentsUpdateAction") : t("cursorProxy.diagAgentsEnableAction"),
      onPress: () => {
        props.close();
        props.openModelsTab?.();
      },
    };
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

        <View selectable class="gap-1.5">
          <Text class="px-0.5 text-[11px] font-medium text-muted-foreground">
            {t("cursorProxy.diagSectionOptional")}
          </Text>
          <View class="overflow-hidden rounded-xl border border-border bg-muted/30">
            <DiagnosticRow
              id="agents-window"
              label={t("cursorProxy.diagAgentsWindow")}
              value={agentsValue()}
              tone={agentsTone()}
              detail={d().agentsWindowState === "outdated"
                ? t("cursorProxy.diagAgentsHookOutdated")
                : d().agentsWindowState === "disabled"
                  ? t("cursorProxy.diagAgentsHookPending")
                  : null}
              action={agentsAction()}
            />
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
            disabled={props.blocked || props.diagnosing}
            accessibilityLabel={props.diagnosing ? t("cursorProxy.diagnosing") : t("cursorProxy.diagRecheck")}
            onPress={props.recheck}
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
