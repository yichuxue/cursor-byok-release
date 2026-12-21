import type { Snapshot } from "cursor-byok/native";
import { appInfo, colorScheme, Image, Text, token, View } from "nsh";
import { Button, Switch, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import moonIcon from "../../assets/mdi/moon.svg";
import sunIcon from "../../assets/mdi/sun.svg";
import { theme } from "../screens/Settings";
import { isInstalledBuild } from "./Build";
import type { UpdaterController } from "./Updater";
import { UserGuide } from "./UserGuide";

function cursorAppLabel(state: string) {
  switch (state) {
    case "running": return t("settings.cursorRunning");
    case "stopped": return t("settings.cursorStopped");
    case "multiple": return t("settings.cursorMultiple");
  }
}

function Hint(props: { text: string }) {
  return (
    <Tooltip class="max-w-[280px] rounded-lg border border-border bg-card px-2.5 py-2 shadow-sm">
      <Text class="text-xs text-foreground">{props.text}</Text>
    </Tooltip>
  );
}

function EditorStatus(props: { enabled: boolean; caState: string; observed: boolean; unsupported: boolean; onSettings: () => void }) {
  const needsTrust = () => props.enabled && props.caState !== "ready";
  const state = () => {
    if (!props.enabled) return { label: t("settings.disabled"), description: t("settings.inferenceScope"), tone: "text-xs text-muted-foreground" };
    if (props.caState !== "ready") return { label: t("settings.trustRequired"), description: t("settings.trustRequiredHint"), tone: "text-xs font-medium text-destructive" };
    if (props.observed) return { label: t("settings.connected"), description: t("settings.connectedHint"), tone: "text-xs font-medium text-primary" };
    return { label: t("settings.pendingVerification"), description: t("settings.pendingVerificationHint"), tone: "text-xs text-muted-foreground" };
  };
  return (
    <View class="shrink-0 flex-row items-center gap-1">
      <Text class="text-xs text-muted-foreground">{t("settings.editor")}</Text>
      <If when={needsTrust()} else={
        <Text role="text" testID="cursor-editor-status" accessibilityDescription={state().description}
          tooltip={<Hint text={state().description} />} class={state().tone}>
          {state().label}
        </Text>
      }>
        <Button testID="cursor-editor-status" accessibilityLabel={state().label} accessibilityDescription={state().description}
          tooltip={<Hint text={state().description} />} onPress={props.onSettings}
          class="h-6 shrink-0 cursor-pointer justify-center rounded-md px-1 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
          <Text class={state().tone}>{state().label}</Text>
        </Button>
      </If>
      <If when={props.enabled && props.unsupported}>
        <Text
          role="text" testID="cursor-editor-status-mode" accessibilityLabel={t("settings.unsupportedMode")}
          accessibilityLiveRegion="polite" tooltip={<Hint text={t("settings.unsupportedMode")} />}
          class="size-4 rounded-full bg-destructive/10 text-center text-xs font-semibold text-destructive"
        >!</Text>
      </If>
    </View>
  );
}

export function StatusBar(props: {
  snapshot?: Snapshot;
  cursorAppState: string;
  busy: boolean;
  setCursorEnabled: (enabled: boolean) => void;
  onModels: () => void;
  onSettings: () => void;
  updater: UpdaterController;
}) {
  const model = () => props.snapshot?.models.find(row => row.isDefault)?.name;
  const dark = () => colorScheme() === "dark";
  const appearance = () => dark() ? t("settings.light") : t("settings.dark");
  return (
    <View testID="desktop-status" class="h-[34px] shrink-0 flex-row items-center gap-3 border-t border-border bg-chrome px-[18px]">
      <If when={props.snapshot}>
        {data => (
          <>
            <View class="shrink-0 flex-row items-center gap-1.5" tooltip={<Hint text={t("settings.inferenceScope")} />}>
              <Switch
                testID="cursor-toggle"
                checked={data().cursorEnabled}
                disabled={props.busy}
                accessibilityLabel={t("settings.localInference")}
                accessibilityHint={t("settings.inferenceScope")}
                onChange={({ checked }) => props.setCursorEnabled(checked)}
                hitSlop={5}
                class="rounded-full disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                trackClass="h-4 w-7 rounded-full bg-muted-foreground p-0.5 checked:bg-action"
                thumbClass="size-3 rounded-full bg-white checked:translate-x-3"
              />
              <Text class={data().cursorEnabled ? "text-xs font-medium text-primary" : "text-xs font-medium text-muted-foreground"}>{t("settings.localInference")}</Text>
            </View>
            <EditorStatus enabled={data().cursorEnabled} caState={data().cursorProxy.caState}
              observed={data().editorInferenceObserved} unsupported={data().editorUnsupportedMode} onSettings={props.onSettings} />
            <If when={data().cursorEnabled ? cursorAppLabel(props.cursorAppState) : undefined}>
              {label => (
                <Text role="text" testID="cursor-app-status" accessibilityLiveRegion="polite" tooltip={<Hint text={label()} />}
                  class="min-w-0 shrink truncate text-xs text-muted-foreground">{label()}</Text>
              )}
            </If>
            <View class="h-3 w-px bg-border" />
            <Button testID="status-model" onPress={props.onModels} class="h-6 min-w-0 max-w-[220px] shrink cursor-pointer flex-row items-center gap-1 rounded-md px-1 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs text-muted-foreground">{t("nav.default")}</Text>
              <Text class="min-w-0 shrink truncate text-xs font-medium text-foreground">{model() ?? t("nav.unset")}</Text>
            </Button>
          </>
        )}
      </If>
      <View class="flex-1" />
      <If when={!isInstalledBuild(appInfo())}>
        <View testID="status-database" tooltip={<Hint text={t("settings.independent")} />}
          class="h-[22px] shrink-0 justify-center rounded-full border border-border bg-muted px-2">
          <Text class="text-xs font-medium text-muted-foreground">{t("nav.development")}</Text>
        </View>
      </If>
      <UserGuide />
      <Button testID="status-theme" accessibilityLabel={appearance()} tooltip={<Hint text={appearance()} />}
        onPress={() => void theme.update(dark() ? "light" : "dark")} class="size-6 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
        <Image src={dark() ? sunIcon : moonIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
      </Button>
      <If when={props.updater.available()}>
        {update => (
          <Button
            testID="status-update-available"
            accessibilityLabel={t("updater.available", { version: update().version })}
            onPress={() => props.updater.openDialog()}
            class="h-[22px] shrink-0 cursor-pointer items-center justify-center rounded-full bg-action px-2.5 transition-colors duration-150 hover:opacity-90 active:opacity-75 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-[11px] font-medium text-primary-foreground">
              {t("updater.badge", { version: update().version })}
            </Text>
          </Button>
        )}
      </If>
      <Button
        testID="status-version"
        accessibilityLabel={t("updater.check")}
        tooltip={<Hint text={t("updater.check")} />}
        onPress={() => {
          if (props.updater.available()) props.updater.openDialog();
          else void props.updater.checkNow({ openDialog: true });
        }}
        class="h-6 shrink-0 cursor-pointer items-center justify-center rounded-md px-1 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary"
      >
        <Text class="font-mono text-xs text-muted-foreground">v{props.updater.version()}</Text>
      </Button>
    </View>
  );
}
