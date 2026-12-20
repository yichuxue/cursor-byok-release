import { effect, Image, keymap, Scroll, signal, Text, token, View, type ScrollRef } from "nsh";
import { Button, Dialog, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import bookIcon from "../../assets/mdi/book-open.svg";
import { scrollbar } from "../ui/Scrollbar";
import { ToastViewport } from "../ui/Toast";

function Step(props: { number: number; heading: string; detail: string }) {
  return (
    <View class="flex-row items-start gap-3">
      <View class="size-6 shrink-0 items-center justify-center rounded-full bg-accent">
        <Text class="text-xs font-semibold tabular-nums text-primary">{props.number}</Text>
      </View>
      <View class="min-w-0 flex-1 gap-1">
        <Text role="header" class="text-[13px] font-semibold text-foreground">{props.heading}</Text>
        <Text testID={`guide-step-${props.number}`} class="text-[13px] text-muted-foreground">{props.detail}</Text>
      </View>
    </View>
  );
}

export function UserGuide() {
  const open = signal(false);
  const close = () => open.set(false);
  let steps: ScrollRef;
  let height = 0;
  let offset = 0;

  effect(() => {
    if (!open()) return;
    const page = () => Math.max(1, height - 32);
    const move = (position: number) => steps.scrollTo({ y: Math.max(0, position), animated: false });
    return keymap.bind({
      up: () => move(offset - 32),
      down: () => move(offset + 32),
      pageup: () => move(offset - page()),
      pagedown: () => move(offset + page()),
      home: () => move(0),
      end: () => steps.scrollToEnd({ animated: false }),
    }, { repeat: true, scope: "window" });
  });

  return (
    <>
      <Button testID="status-help" accessibilityLabel={t("guide.title")} onPress={() => open.set(true)}
        tooltip={<Tooltip class="rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
          <Text class="text-xs text-foreground">{t("guide.title")}</Text>
        </Tooltip>}
        class="size-6 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
        <Image src={bookIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
      </Button>
      <If when={open()}>
        <Dialog testID="guide-dialog" accessibilityLabel={t("guide.title")} onOpenChange={close} onOpen={() => steps.focus()}
          animation="fade" backdropClass="bg-black/45" closeOnEscape closeOnBackdropPress
          class="m-auto h-[90%] max-h-[500px] w-[90%] max-w-[660px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
          <View selectable class="shrink-0 gap-1 border-b border-border bg-muted/50 px-5 py-3.5">
            <Text testID="guide-title" role="header" class="text-base font-semibold text-foreground">{t("guide.title")}</Text>
            <Text testID="guide-connection" class="text-xs text-muted-foreground">{t("guide.connection")}</Text>
          </View>
          <Scroll testID="guide-steps" focusable scrollbar={scrollbar(t("guide.title"))}
            ref={ref => { steps = ref; offset = 0; }} onLayout={({ bounds }) => { height = bounds.size.height; }}
            onScroll={event => { offset = event.offset.y; }}
            class="min-h-0 flex-1 focus-visible:ring-2 focus-visible:ring-primary" contentClass="gap-4 px-5 py-4">
            <View selectable class="gap-4">
              <Step number={1} heading={t("setup.add")} detail={t("guide.model", { page: t("nav.models") })} />
              <Step number={2} heading={t("cursorProxy.title")} detail={t("guide.proxy", {
                page: t("nav.settings"), toggle: t("settings.localInference"),
              })} />
              <Step number={3} heading={t("guide.useInCursor")} detail={t("guide.history", { page: t("nav.calls") })} />
            </View>
          </Scroll>
          <View class="shrink-0 flex-row justify-end border-t border-border px-5 py-3">
            <Button testID="guide-close" onPress={close} accessibilityLabel={t("guide.close")}
              class="h-8 cursor-pointer justify-center rounded-lg border border-border px-4 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-[13px] font-medium text-foreground">{t("guide.close")}</Text>
            </Button>
          </View>
          <ToastViewport inDialog />
        </Dialog>
      </If>
    </>
  );
}
