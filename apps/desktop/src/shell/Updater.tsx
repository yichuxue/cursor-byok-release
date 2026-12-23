import { appInfo, cleanup, Image, locale, openUrl, Scroll, signal, Text, token, View } from "nsh";
import { Button, Dialog, TextView, type TextViewClasses } from "nsh/base";
import { t } from "nsh/i18n";
import { checkForUpdate, downloadUpdate, installAndRestart, type AppUpdate, type UpdateProgress } from "nsh/updater";
import closeIcon from "../../assets/mdi/close.svg";
import { DEFAULT_TOAST_TIMEOUT, type ToastController } from "../ui/Toast";
import { isInstalledBuild } from "./Build";

const INITIAL_CHECK_DELAY_MS = 3_000;
const PERIODIC_CHECK_INTERVAL_MS = 4 * 60 * 60 * 1000;
const LANG_SECTION_RE = /<!--\s*lang:([A-Za-z0-9-]+)\s*-->([\s\S]*?)<!--\s*\/lang:\1\s*-->/gi;
const LANG_MARKER_RE = /<!--\s*\/?lang:[A-Za-z0-9-]+\s*-->/gi;

const notesClasses: TextViewClasses = {
  root: "gap-2 text-xs leading-relaxed text-foreground",
  heading: "font-semibold text-foreground",
  heading1: "pt-0.5 text-sm leading-snug",
  heading2: "pt-1 text-[13px] leading-snug",
  heading3: "pt-0.5 text-xs leading-snug",
  paragraph: "text-xs leading-relaxed text-foreground/90",
  blockquote: "border-l-2 border-primary/50 py-0.5 pl-2.5 text-muted-foreground",
  list: "gap-1.5",
  listItem: "gap-1.5",
  listMarker: "text-xs text-muted-foreground",
  listItemContent: "gap-1",
  strong: "font-semibold text-foreground",
  code: "rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground",
  codeBlock: "rounded-md border border-border bg-background/80 p-2",
  codeBlockCode: "font-mono text-[11px] leading-relaxed text-foreground",
  link: "text-primary underline",
  rule: "my-1 border-t border-border/70",
};

export function localizeReleaseNotes(raw: string | null | undefined, activeLocale: string): string {
  const text = raw?.trim() ?? "";
  if (!text) return "";
  const sections: { tag: string; body: string }[] = [];
  for (const match of text.matchAll(LANG_SECTION_RE)) {
    const tag = match[1]?.trim();
    const body = match[2]?.trim();
    if (tag && body) sections.push({ tag, body });
  }
  if (sections.length > 0) {
    const target = activeLocale.trim().toLowerCase();
    const primary = target.split("-")[0] ?? "";
    const chosen = sections.find(section => section.tag.toLowerCase() === target)
      ?? sections.find(section => section.tag.toLowerCase().split("-")[0] === primary)
      ?? sections[0];
    return chosen.body;
  }
  return text.replace(LANG_MARKER_RE, "").trim();
}

export type UpdatePhase =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "installing"
  | "error";

export interface UpdaterDriver {
  isInstalled(): boolean;
  version(): string;
  check(localeTag?: string): Promise<AppUpdate | null>;
  download(onProgress: (progress: UpdateProgress) => void, signal: AbortSignal): Promise<void>;
  installAndRestart(): Promise<void>;
  openUrl(url: string): Promise<void>;
}

const nativeDriver: UpdaterDriver = {
  isInstalled: () => isInstalledBuild(appInfo()),
  version: () => appInfo().version ?? "0.0.0",
  check: localeTag => checkForUpdate(localeTag ? { locale: localeTag } : undefined),
  download: (onProgress, signal) => downloadUpdate(onProgress, { signal }),
  installAndRestart: () => installAndRestart(),
  openUrl: async url => {
    const result = await openUrl(url);
    if (!result.opened) throw new Error("open url failed");
  },
};

function formatBytes(bytes: number) {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${Math.round(bytes)} B`;
}

function isAbortError(error: unknown) {
  return error instanceof Error && (error.name === "AbortError" || (error as { code?: string }).code === "ABORT_ERR");
}

export function createUpdater(toast: ToastController, driver: UpdaterDriver = nativeDriver) {
  const phase = signal<UpdatePhase>("idle");
  const available = signal<AppUpdate | null>(null);
  const progress = signal<UpdateProgress | null>(null);
  const dialogOpen = signal(false);
  let abortController: AbortController | undefined;
  let active = true;

  async function runCheck(quiet: boolean, openDialog: boolean) {
    if (!active) return;
    if (!driver.isInstalled()) {
      if (!quiet) {
        toast.show({
          id: "updater-status",
          testID: "updater-dev-toast",
          tone: "info",
          message: () => t("updater.devHint"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
      }
      return;
    }
    const currentPhase = phase();
    if (currentPhase === "checking" || currentPhase === "downloading" || currentPhase === "installing") {
      if (openDialog && available()) dialogOpen.set(true);
      return;
    }
    const previous = available();
    phase.set("checking");
    try {
      const update = await driver.check(locale());
      if (!active) return;
      if (update) {
        available.set(update);
        phase.set("available");
        if (openDialog) dialogOpen.set(true);
      } else {
        available.set(null);
        phase.set("up_to_date");
        if (!quiet) {
          toast.show({
            id: "updater-status",
            testID: "updater-uptodate-toast",
            tone: "success",
            message: () => t("updater.upToDate"),
            timeout: DEFAULT_TOAST_TIMEOUT,
          });
        }
      }
    } catch {
      if (!active) return;
      phase.set(previous ? "available" : "error");
      if (!quiet) {
        toast.show({
          id: "updater-status",
          testID: "updater-error-toast",
          tone: "error",
          message: () => t("updater.checkFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
      }
    }
  }

  async function startInstall() {
    const update = available();
    if (!active || !update || phase() === "downloading" || phase() === "installing") return;
    if (!update.canInstall) {
      try {
        await driver.openUrl(update.url);
      } catch {
        if (!active) return;
        toast.show({
          id: "updater-status",
          testID: "updater-error-toast",
          tone: "error",
          message: () => t("updater.downloadFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
      }
      return;
    }
    const controller = new AbortController();
    abortController = controller;
    progress.set({ received: 0, total: null });
    phase.set("downloading");
    try {
      await driver.download(next => {
        if (active && abortController === controller) progress.set(next);
      }, controller.signal);
      if (!active || controller.signal.aborted) return;
      phase.set("installing");
      await driver.installAndRestart();
    } catch (error) {
      if (!active) return;
      progress.set(null);
      phase.set("available");
      if (!isAbortError(error)) {
        toast.show({
          id: "updater-status",
          testID: "updater-error-toast",
          tone: "error",
          message: () => t("updater.downloadFailed"),
          timeout: DEFAULT_TOAST_TIMEOUT,
        });
      }
    } finally {
      if (abortController === controller) abortController = undefined;
    }
  }

  function cancelDownload() {
    abortController?.abort();
  }

  function openDialog() {
    if (available()) dialogOpen.set(true);
  }

  function closeDialog() {
    if (phase() === "installing") return;
    if (phase() === "downloading") cancelDownload();
    dialogOpen.set(false);
  }

  function openLink(url: string) {
    if (!/^https?:\/\//i.test(url)) return;
    void driver.openUrl(url).catch(() => {});
  }

  let initialTimer: number | undefined;
  let periodicTimer: number | undefined;
  if (driver.isInstalled()) {
    initialTimer = setTimeout(() => {
      void runCheck(true, false);
    }, INITIAL_CHECK_DELAY_MS);
    periodicTimer = setInterval(() => {
      void runCheck(true, false);
    }, PERIODIC_CHECK_INTERVAL_MS);
  }

  cleanup(() => {
    active = false;
    if (initialTimer !== undefined) clearTimeout(initialTimer);
    if (periodicTimer !== undefined) clearInterval(periodicTimer);
    abortController?.abort();
    toast.clear("updater-status");
  });

  return {
    isInstalled: () => driver.isInstalled(),
    version: () => driver.version(),
    phase,
    available,
    progress,
    dialogOpen,
    checkNow: (options?: { openDialog?: boolean }) => runCheck(false, options?.openDialog ?? true),
    startInstall,
    cancelDownload,
    openDialog,
    closeDialog,
    openLink,
  };
}

export type UpdaterController = ReturnType<typeof createUpdater>;

function progressText(progress: UpdateProgress | null) {
  if (!progress || progress.received <= 0) return t("updater.downloading");
  if (progress.total && progress.total > 0) {
    const percent = Math.min(100, Math.round((progress.received / progress.total) * 100));
    return t("updater.downloadingProgress", {
      percent: String(percent),
      received: formatBytes(progress.received),
      total: formatBytes(progress.total),
    });
  }
  return t("updater.downloadingBytes", { received: formatBytes(progress.received) });
}

function progressPercent(progress: UpdateProgress | null) {
  if (!progress?.total || progress.total <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round((progress.received / progress.total) * 100)));
}

export function UpdaterSettingsCard(props: { updater: UpdaterController }) {
  const { updater } = props;
  const checking = () => updater.phase() === "checking";
  const busy = () => checking() || updater.phase() === "downloading" || updater.phase() === "installing";
  const statusHint = () => {
    if (!updater.isInstalled()) return t("updater.devHint");
    const update = updater.available();
    switch (updater.phase()) {
      case "checking": return t("updater.checking");
      case "downloading": return progressText(updater.progress());
      case "installing": return t("updater.installing");
      case "up_to_date": return t("updater.upToDate");
      case "available": return update ? t("updater.available", { version: update.version }) : t("updater.upToDate");
      case "error": return t("updater.checkFailed");
      default: return t("updater.currentVersion", { version: updater.version() });
    }
  };
  return (
    <View testID="updater-card" class="overflow-hidden rounded-[14px] border border-border bg-card">
      <View selectable class="h-11 flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px]">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("updater.title")}</Text>
        <Text testID="updater-version" class="font-mono text-xs text-muted-foreground">v{updater.version()}</Text>
      </View>
      <View class="flex-row flex-wrap items-center justify-between gap-3 px-[18px] py-3.5">
        <View selectable class="min-w-0 flex-1">
          <Text
            testID="updater-status-text"
            role="text"
            accessibilityLiveRegion="polite"
            class={updater.available() ? "text-[13px] font-medium text-primary"
              : updater.phase() === "error" ? "text-[13px] text-destructive" : "text-[13px] text-muted-foreground"}
          >
            {statusHint()}
          </Text>
        </View>
        <View style={{ userSelect: "none" }} class="flex-row items-center gap-2">
          <If when={updater.available()}>
            {update => (
              <Button
                testID="updater-open-install"
                disabled={updater.phase() === "installing"}
                onPress={() => updater.openDialog()}
                class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-action px-3 transition-colors duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
              >
                <Text class="text-xs font-medium text-primary-foreground">
                  {update().canInstall ? t("updater.install") : t("updater.openDownload")}
                </Text>
              </Button>
            )}
          </If>
          <Button
            testID="updater-check"
            accessibilityLabel={t("updater.check")}
            disabled={busy()}
            onPress={() => void updater.checkNow({ openDialog: true })}
            class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border bg-card px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
          >
            <Text class="text-xs font-medium text-foreground">
              {checking() ? t("updater.checking") : t("updater.check")}
            </Text>
          </Button>
        </View>
      </View>
    </View>
  );
}

export function UpdateDialog(props: { updater: UpdaterController }) {
  const { updater } = props;
  return (
    <If when={updater.dialogOpen() ? updater.available() : null}>
      {update => {
        const downloading = () => updater.phase() === "downloading";
        const installing = () => updater.phase() === "installing";
        const percent = () => progressPercent(updater.progress());
        const title = () => t("updater.available", { version: update().version });
        const notesMarkdown = () => localizeReleaseNotes(update().notes, locale()) || t("updater.noNotes");
        return (
          <Dialog
            testID="updater-dialog"
            accessibilityLabel={title()}
            animation="fade"
            backdropTestID="updater-backdrop"
            backdropClass="bg-black/45"
            closeOnBackdropPress={!installing()}
            closeOnEscape={!installing()}
            closeOnSwipe={false}
            onOpenChange={() => updater.closeDialog()}
            class="m-auto w-[90%] max-w-[560px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
          >
            <View class="flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px] py-3">
              <View selectable class="min-w-0 flex-1">
                <Text testID="updater-dialog-title" role="header" class="truncate text-sm font-semibold text-foreground">{title()}</Text>
              </View>
              <Button
                testID="updater-dialog-close"
                accessibilityLabel={t("updater.close")}
                disabled={installing()}
                onPress={() => updater.closeDialog()}
                class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
              >
                <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
              </Button>
            </View>
            <View selectable class="gap-3 px-[18px] py-3.5">
              <Text class="text-xs font-medium text-muted-foreground">{t("updater.notes")}</Text>
              <Scroll class="max-h-[280px] rounded-lg border border-border bg-muted/40" contentClass="p-3.5">
                <TextView
                  testID="updater-dialog-notes"
                  markdown={notesMarkdown()}
                  options={{ math: false, images: false }}
                  classes={notesClasses}
                  onLinkPress={({ url }) => updater.openLink(url)}
                />
              </Scroll>
              <If when={!update().canInstall}>
                <Text testID="updater-dialog-manual-hint" class="text-xs text-muted-foreground">{t("updater.cannotAutoInstall")}</Text>
              </If>
              <If when={downloading()}>
                <View class="gap-1.5">
                  <Text testID="updater-dialog-progress" class="text-xs tabular-nums text-muted-foreground">
                    {progressText(updater.progress())}
                  </Text>
                  <View class="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                    <View class="h-full rounded-full bg-action" style={{ width: `${percent()}%` }} />
                  </View>
                </View>
              </If>
              <If when={installing()}>
                <Text testID="updater-dialog-installing" class="text-xs font-medium text-primary">{t("updater.installing")}</Text>
              </If>
            </View>
            <View style={{ userSelect: "none" }} class="flex-row items-center justify-end gap-2 border-t border-border px-[18px] py-3">
              <If when={downloading()} else={
                <Button
                  testID="updater-dialog-later"
                  disabled={installing()}
                  onPress={() => updater.closeDialog()}
                  class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                >
                  <Text class="text-[13px] font-medium text-foreground">{t("updater.close")}</Text>
                </Button>
              }>
                <Button
                  testID="updater-dialog-cancel"
                  onPress={() => updater.cancelDownload()}
                  class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary"
                >
                  <Text class="text-[13px] font-medium text-foreground">{t("updater.cancel")}</Text>
                </Button>
              </If>
              <Button
                testID="updater-dialog-install"
                disabled={downloading() || installing()}
                onPress={() => void updater.startInstall()}
                class="h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-action px-3 transition-colors duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
              >
                <Text class="text-[13px] font-medium text-primary-foreground">
                  {installing() ? t("updater.installing")
                    : downloading() ? t("updater.downloading")
                      : update().canInstall ? t("updater.install") : t("updater.openDownload")}
                </Text>
              </Button>
            </View>
          </Dialog>
        );
      }}
    </If>
  );
}
