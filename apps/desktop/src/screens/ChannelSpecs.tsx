import type { DiscoveredModel } from "../shell/GatewayTypes";
import { Scroll, Text, View } from "nsh";
import { Button, Dialog } from "nsh/base";
import { t } from "nsh/i18n";
import { ToastViewport } from "../ui/Toast";
import { count } from "./CallFormat";

export function hasSpecs(model: DiscoveredModel) {
  return model.contextWindowTokens != null || model.maxInputTokens != null || model.maxOutputTokens != null || model.imageInput != null;
}

export function ChannelSpecs(props: { model: DiscoveredModel; close: () => void }) {
  return (
    <Dialog testID="channels-specs-dialog" accessibilityLabel={t("channels.specsNote")} animation="fade" backdropClass="bg-black/45"
      onOpenChange={props.close} class="m-auto w-[90%] max-w-[540px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="shrink-0 gap-1 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text testID="channels-specs-note" role="header" class="text-sm font-semibold text-foreground">{t("channels.specsNote")}</Text>
        <Text class="text-xs text-muted-foreground">{t("channels.specsHint")}</Text>
      </View>
      <Scroll testID="channels-specs-scroll" class="max-h-[300px]" contentClass="gap-3 px-[18px] py-3.5">
        <View selectable class="gap-2">
          <Text testID="channels-specs-id" role="text" accessibilityLabel={props.model.id} class="font-mono text-[13px] font-semibold text-foreground">{props.model.id}</Text>
          <If when={props.model.contextWindowTokens}>{tokens => (
            <Text testID="channels-specs-window" role="text" class="text-[13px] tabular-nums text-foreground">{t("channels.specsWindow", { tokens: count(tokens()) })}</Text>
          )}</If>
          <If when={props.model.maxInputTokens}>{tokens => (
            <Text testID="channels-specs-input" role="text" class="text-[13px] tabular-nums text-foreground">{t("channels.specsInput", { tokens: count(tokens()) })}</Text>
          )}</If>
          <If when={props.model.maxOutputTokens}>{tokens => (
            <Text testID="channels-specs-output" role="text" class="text-[13px] tabular-nums text-foreground">{t("channels.specsOutput", { tokens: count(tokens()) })}</Text>
          )}</If>
          <If when={props.model.imageInput != null}>
            <Text testID="channels-specs-image" role="text" class="text-[13px] text-foreground">{t(props.model.imageInput ? "channels.specsImageYes" : "channels.specsImageNo")}</Text>
          </If>
        </View>
      </Scroll>
      <View class="shrink-0 flex-row justify-end border-t border-border px-[18px] py-3">
        <Button testID="channels-specs-close" accessibilityLabel={t("channels.close")} onPress={props.close}
          class="h-8 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("channels.close")}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
  );
}
