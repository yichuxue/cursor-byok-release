import { cleanup, context, effect, Image, Overlay, Scroll, signal, Text, token, View } from "nsh";
import { Button, Toast, ToastManager, type ToastEntry, type ToastMotion } from "nsh/base";
import { t } from "nsh/i18n";
import checkIcon from "../../assets/mdi/check.svg";
import closeIcon from "../../assets/mdi/close.svg";
import exclamationIcon from "../../assets/mdi/exclamation.svg";
import infoIcon from "../../assets/mdi/information-symbol.svg";

export const DEFAULT_TOAST_TIMEOUT = 5000;

export type ToastTone = "error" | "warning" | "info" | "success";

export interface ToastAction {
  label: () => string;
  testID?: string;
  disabled?: () => boolean;
  busy?: () => boolean;
  accessibilityLabel?: () => string;
  accessibilityHint?: () => string;
  onPress: () => void;
}

export interface ToastSpec {
  id: string;
  testID?: string;
  tone?: ToastTone;
  role?: () => "alert" | "text" | undefined;
  message: () => string;
  description?: () => string | undefined;
  descriptionTestID?: string;
  hints?: () => string[];
  action?: ToastAction;
  dismissible?: boolean;
  dismissTestID?: string;
  dismissLabel?: () => string;
  onDismiss?: () => void;
  timeout?: number | null;
}

interface StoredToast extends ToastSpec {
  version: number;
  tone: ToastTone;
  timeout: number | null;
}

interface RenderedToast {
  id: string;
  status: ToastEntry["status"];
  item: StoredToast;
}

const MOTION: ToastMotion = {
  duration: 240,
  exitDuration: 200,
  collapsedPeek: 0,
  expandedGap: 8,
  collapsedScaleStep: 0,
  collapsedVisible: 5,
};

const MAX_VISIBLE = 5;

export interface ToastController {
  show(spec: ToastSpec): void;
  dismiss(id: string): void;
  clear(id: string): void;
  entries(): RenderedToast[];
  setHovered(value: boolean): void;
  registerHost(id: number): () => void;
  isTopHost(id: number): boolean;
  dispose(): void;
}

const noopToast: ToastController = {
  show() {},
  dismiss() {},
  clear() {},
  entries: () => [],
  setHovered() {},
  registerHost: () => () => {},
  isTopHost: () => false,
  dispose() {},
};

export const ToastContext = context<ToastController>(noopToast);

export function useToast() {
  return ToastContext();
}

export function createToastController(visible: () => boolean = () => true): ToastController {
  const manager = new ToastManager(MOTION);
  const entries = signal<RenderedToast[]>([]);
  const hosts = signal<number[]>([]);
  const hovered = signal(false);
  const activeVersions = new Map<string, number>();
  const payloads = new Map<string, StoredToast>();
  let sequence = 0;
  let timer: ReturnType<typeof setInterval> | undefined;
  let disposed = false;

  function stopTimer() {
    if (timer !== undefined) {
      clearInterval(timer);
      timer = undefined;
    }
  }

  function needsTick(list: ToastEntry[]) {
    for (const entry of list) {
      if (entry.status !== "present") return true;
      if (hovered() || !visible()) continue;
      const item = payloads.get(entry.id);
      if (item && item.version === entry.value && item.timeout !== null && Number.isFinite(item.timeout)) return true;
    }
    return false;
  }

  function advanceManager(paused: boolean) {
    const advance = manager.advance(paused);
    for (const removed of advance.removed) {
      const item = payloads.get(removed.id);
      if (item && activeVersions.get(removed.id) === item.version && removed.value === item.version) {
        activeVersions.delete(removed.id);
        payloads.delete(removed.id);
        item.onDismiss?.();
      }
    }
    return advance;
  }

  function sync() {
    if (disposed) return;
    const all = manager.entries();
    const visibleEntries = manager.visible(MAX_VISIBLE);
    const rendered: RenderedToast[] = [];
    for (let i = visibleEntries.length - 1; i >= 0; i--) {
      const entry = visibleEntries[i];
      const item = payloads.get(entry.id);
      if (!item || activeVersions.get(entry.id) !== item.version || entry.value !== item.version) continue;
      rendered.push({ id: entry.id, status: entry.status, item });
    }
    entries.set(rendered);
    if (rendered.length === 0) hovered.set(false);
    if (all.length > 0 && needsTick(all)) ensureTimer();
    else stopTimer();
  }

  function tick() {
    if (disposed) {
      stopTimer();
      return;
    }
    const advance = advanceManager(hovered() || !visible());
    if (advance.changed || manager.isEmpty()) sync();
  }

  function ensureTimer() {
    if (disposed || timer !== undefined) return;
    timer = setInterval(tick, 32);
  }

  function show(spec: ToastSpec) {
    if (disposed) return;
    const version = ++sequence;
    const timeout = spec.timeout === undefined ? DEFAULT_TOAST_TIMEOUT : spec.timeout;
    const stored: StoredToast = {
      ...spec,
      version,
      tone: spec.tone ?? "error",
      timeout,
    };
    activeVersions.set(spec.id, version);
    payloads.set(spec.id, stored);
    manager.push(spec.id, version, { timeout });
    sync();
  }

  function clear(id: string) {
    if (disposed) return;
    const existed = activeVersions.delete(id);
    payloads.delete(id);
    manager.dismiss(id);
    if (existed) sync();
  }

  function dismiss(id: string) {
    if (disposed) return;
    if (!activeVersions.has(id)) return;
    if (manager.dismiss(id)) sync();
  }

  function registerHost(id: number) {
    hovered.set(false);
    hosts.update(list => [...list, id]);
    return () => {
      hovered.set(false);
      hosts.update(list => list.filter(entry => entry !== id));
    };
  }

  function dispose() {
    if (disposed) return;
    disposed = true;
    stopTimer();
    activeVersions.clear();
    payloads.clear();
    entries.set([]);
    manager.dispose();
  }

  let wasPaused = hovered() || !visible();
  effect(() => {
    const isHovered = hovered();
    const isVisible = visible();
    const nextPaused = isHovered || !isVisible;
    if (disposed) return;
    if (nextPaused !== wasPaused) {
      if (!manager.isEmpty()) advanceManager(wasPaused);
      wasPaused = nextPaused;
    }
    sync();
  });

  cleanup(dispose);

  return {
    show,
    dismiss,
    clear,
    entries,
    setHovered: hovered.set,
    registerHost,
    isTopHost: id => hosts()[hosts().length - 1] === id,
    dispose,
  };
}

let nextHostId = 0;

function toastToneStyle(tone: ToastTone) {
  switch (tone) {
    case "success":
      return {
        src: checkIcon,
        badge: "border-primary/35 bg-primary/[0.12]",
        shellBorder: "border-input",
        tint: () => token("primary"),
      };
    case "error":
      return {
        src: closeIcon,
        badge: "border-destructive/35 bg-destructive/[0.14]",
        shellBorder: "border-destructive/45",
        tint: () => token("destructive"),
      };
    case "warning":
      return {
        src: exclamationIcon,
        badge: "border-chart-output/35 bg-chart-output/[0.14]",
        shellBorder: "border-chart-output/40",
        tint: () => token("chart-output"),
      };
    case "info":
      return {
        src: infoIcon,
        badge: "border-primary/35 bg-primary/[0.12]",
        shellBorder: "border-input",
        tint: () => token("primary"),
      };
  }
}

export function ToastViewport(props: { inDialog?: boolean }) {
  const controller = useToast();
  const hostId = ++nextHostId;
  cleanup(controller.registerHost(hostId));
  const active = () => controller.isTopHost(hostId) && controller.entries().length > 0;

  return (
    <If when={active()}>
      <Overlay style={{ pointerEvents: "box-none" }} class={`inset-0 items-center justify-start px-4 ${props.inDialog ? "pt-3" : "pt-[60px]"}`}>
        <View
          testID="toast-viewport"
          style={{ pointerEvents: "box-none" }}
          onMouseEnter={() => controller.setHovered(true)}
          onMouseLeave={() => controller.setHovered(false)}
          class="max-w-[400px] items-center gap-2"
        >
          <Each of={controller.entries()} key={entry => entry.id}>
            {entry => {
              const item = () => entry().item;
              const tone = () => item().tone;
              const style = () => toastToneStyle(tone());
              const message = () => item().message();
              const description = () => item().description?.();
              const hints = () => item().hints?.() ?? [];
              const action = () => item().action;
              const compact = () => !description() && hints().length === 0 && !action();
              const ending = () => entry().status === "ending";
              const role = () => item().role
                ? item().role!()
                : tone() === "error" || tone() === "warning" ? "alert" : "text";
              const dismissible = () => item().dismissible ?? (item().timeout !== null);
              const dismissLabel = () => item().dismissLabel?.() ?? t("channels.close");
              return (
                <Toast
                  testID={`toast-${entry().id}`}
                  style={{
                    pointerEvents: ending() ? "none" : "auto",
                    transitionProperty: "opacity, transform",
                    transitionDuration: ending() ? "200ms" : "240ms",
                    transitionTimingFunction: ending()
                      ? "cubic-bezier(0.4, 0, 1, 1)"
                      : "spring(320, 28)",
                  }}
                  transitionStatus={entry().status}
                  accessibilityLabel={message()}
                  swipeDirection={dismissible() ? "up" : null}
                  onDismissRequest={() => { if (dismissible()) controller.dismiss(entry().id); }}
                  startingClass="opacity-0 -translate-y-4 scale-95"
                  endingClass="opacity-0 -translate-y-3 scale-95"
                  swipingClass="transition-none"
                  class={`max-w-[400px] flex-row gap-2 border bg-selected shadow-xl ${style().shellBorder} ${
                    compact()
                      ? `min-h-[36px] items-center rounded-full py-[6px] pl-[6px] ${dismissible() ? "pr-[7px]" : "pr-3.5"}`
                      : "items-start rounded-[18px] px-3 py-2.5"
                  }`}
                >
                  <View
                    testID={`toast-icon-${entry().id}`}
                    class={`size-[22px] shrink-0 items-center justify-center rounded-full border ${compact() ? "" : "mt-0.5"} ${style().badge}`}
                  >
                    <Image src={style().src} class="size-[13px]" style={{ tintColor: style().tint() }} />
                  </View>
                  <View selectable class="min-w-0 shrink gap-1">
                    <Text
                      testID={item().testID ?? `toast-message-${entry().id}`}
                      role={role()}
                      accessibilityLiveRegion="polite"
                      class="text-xs font-medium text-foreground"
                    >
                      {message()}
                    </Text>
                    <If when={description()}>
                      {detail => (
                        <Scroll class="max-h-24" contentClass="pr-1">
                          <Text
                            testID={item().descriptionTestID}
                            role="text"
                            accessibilityLiveRegion="polite"
                            class="text-xs text-muted-foreground"
                          >
                            {detail()}
                          </Text>
                        </Scroll>
                      )}
                    </If>
                    <Each of={hints()}>
                      {hint => <Text class="text-xs text-muted-foreground">{hint()}</Text>}
                    </Each>
                    <If when={action()}>
                      {act => (
                        <View class="flex-row items-center pt-1" style={{ userSelect: "none" }}>
                          <Button
                            testID={act().testID}
                            disabled={act().disabled?.()}
                            busy={act().busy?.()}
                            accessibilityLabel={act().accessibilityLabel?.() ?? act().label()}
                            accessibilityHint={act().accessibilityHint?.()}
                            onPress={act().onPress}
                            class={`h-6 shrink-0 cursor-pointer justify-center rounded-full border px-2.5 transition-colors duration-150 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary ${
                              tone() === "error"
                                ? "border-destructive/35 bg-destructive/10 hover:bg-destructive/20"
                                : "border-border bg-card hover:border-foreground/25 hover:bg-foreground/[0.10]"
                            }`}
                          >
                            <Text class={`text-xs font-medium ${tone() === "error" ? "text-destructive" : "text-foreground"}`}>
                              {act().label()}
                            </Text>
                          </Button>
                        </View>
                      )}
                    </If>
                  </View>
                  <If when={dismissible()}>
                    <Button
                      testID={item().dismissTestID ?? `toast-dismiss-${entry().id}`}
                      style={{ userSelect: "none" }}
                      accessibilityLabel={dismissLabel()}
                      onPress={() => controller.dismiss(entry().id)}
                      class={`size-5 shrink-0 cursor-pointer items-center justify-center rounded-full opacity-45 transition-opacity duration-150 hover:bg-foreground/[0.08] hover:opacity-100 active:bg-foreground/[0.14] focus-visible:ring-2 focus-visible:ring-primary ${compact() ? "" : "mt-0.5"}`}
                    >
                      <Image src={closeIcon} class="size-3" style={{ tintColor: token("muted-foreground") }} />
                    </Button>
                  </If>
                </Toast>
              );
            }}
          </Each>
        </View>
      </Overlay>
    </If>
  );
}
