import type { ModelPricing } from "cursor-byok/native";
import { signal, Text, View } from "nsh";
import { Button } from "nsh/base";
import { t } from "nsh/i18n";
import { PricingDialog } from "./ModelPricingForm";

export interface GlobalPricingActions {
  load: () => Promise<ModelPricing>;
  save: (value: ModelPricing, dialogOpen: () => boolean) => Promise<boolean>;
}

export function GlobalPricing(props: { actions: GlobalPricingActions; blocked: boolean }) {
  const editing = signal(false);

  async function load() {
    const prices = await props.actions.load();
    return { current: { ...prices, mode: "custom" }, missing: prices.mode === "unknown" };
  }

  return (
    <View testID="global-pricing-panel" class="flex-row items-center gap-4 rounded-[14px] border border-border bg-card px-[18px] py-3.5">
      <View selectable class="min-w-0 flex-1 gap-1">
        <Text role="header" class="text-[13px] font-semibold text-foreground">{t("pricing.global")}</Text>
        <Text class="text-xs text-muted-foreground">{t("pricing.globalHint")}</Text>
      </View>
      <Button testID="global-pricing-open" disabled={props.blocked} onPress={() => editing.set(true)}
        accessibilityLabel={t("pricing.globalEdit")} accessibilityHint={t("pricing.globalHint")}
        class="h-8 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
        <Text class="text-xs font-medium text-foreground">{t("pricing.globalEdit")}</Text>
      </Button>
      <If when={editing()}>
        <PricingDialog load={load} save={props.actions.save} blocked={props.blocked} close={() => editing.set(false)} />
      </If>
    </View>
  );
}
