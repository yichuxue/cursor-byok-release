import type { ModelLimits, ModelPricing } from "../shell/GatewayTypes";
import { Image, resource, signal, Text, token, View } from "nsh";
import { Button, Dialog, Radio, RadioGroup, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import closeIcon from "../../assets/mdi/close.svg";
import { ToastViewport } from "../ui/Toast";
import { LimitsPanel, limitsIssue, type LimitsActions, type LimitsTarget } from "./ModelLimitsForm";
import { ModelPricingPanel, type PricingActions, type PricingData } from "./ModelPricingForm";

export type ModelSettingsTarget = LimitsTarget;

const sections = [
  { id: "limits", label: () => t("limits.action") },
  { id: "pricing", label: () => t("pricing.action") },
] as const;

type Section = (typeof sections)[number]["id"];

export function ModelSettingsForm(props: {
  target: ModelSettingsTarget;
  limits: LimitsActions;
  pricing: PricingActions;
  stale: boolean;
  blocked?: boolean;
  close: () => void;
}) {
  const { id, version } = props.target;
  const section = signal<Section>("limits");
  const saving = signal(false);
  const localStale = signal(false);
  const limitsSaved = resource(() => props.limits.load(id, version));
  const limitsDraft = signal<ModelLimits | undefined>(undefined);
  const pricingRequested = signal(false);
  const pricingSaved = resource<boolean, PricingData>(pricingRequested, async () => {
    const { modelOverride, inherited } = await props.pricing.load(id);
    return { current: modelOverride ?? inherited, inherited };
  });
  const pricingDraft = signal<ModelPricing | undefined>(undefined);
  const effectiveStale = () => props.stale || localStale() || limitsIssue(limitsSaved.error()) === "limits.stale";
  const title = () => t("models.settingsNamed", { name: props.target.name });

  return (
    <Dialog
      testID="model-settings-dialog"
      accessibilityLabel={title()}
      animation="fade"
      backdropTestID="model-settings-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()}
      closeOnEscape={!saving()}
      closeOnSwipe={false}
      onOpenChange={() => { if (!saving()) props.close(); }}
      class="m-auto w-[90%] max-w-[620px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="flex-row items-center gap-3 border-b border-border bg-muted/50 px-[18px] py-2.5">
        <View selectable class="min-w-0 flex-1">
          <Text testID="model-settings-title" role="header" class="truncate text-sm font-semibold text-foreground" tooltip={
            <Tooltip class="max-w-[440px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
              <Text class="text-xs text-foreground">{title()}</Text>
            </Tooltip>
          }>{title()}</Text>
        </View>
        <RadioGroup
          axis="horizontal"
          accessibilityLabel={t("models.settingsAction")}
          style={{ userSelect: "none" }}
          class="flex-row gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5"
        >
          <Each of={sections}>{item => {
            const active = () => section() === item().id;
            return (
              <Radio
                testID={`model-settings-tab-${item().id}`}
                accessibilityLabel={item().label()}
                checked={active()}
                disabled={saving()}
                onChange={({ checked }) => {
                  if (checked && !saving()) {
                    if (item().id === "pricing" && !effectiveStale()) pricingRequested.set(true);
                    section.set(item().id);
                  }
                }}
                class={`group h-6 items-center justify-center rounded-[7px] border px-2.5 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-50 ${
                  active()
                    ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
                    : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.07] active:bg-foreground/[0.12]"
                }`}
              >
                <Text class={`text-xs font-medium transition-colors duration-150 ${
                  active() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
                }`}>{item().label()}</Text>
              </Radio>
            );
          }}</Each>
        </RadioGroup>
        <Button
          testID="model-settings-close"
          accessibilityLabel={t("channels.close")}
          disabled={saving()}
          onPress={props.close}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <If when={section() === "limits"} else={
        <ModelPricingPanel
          target={props.target}
          pricing={props.pricing}
          saved={pricingSaved}
          draft={pricingDraft}
          stale={effectiveStale()}
          blocked={props.blocked}
          onSavingChange={saving.set}
          close={props.close}
        />
      }>
        <LimitsPanel
          target={props.target}
          limits={props.limits}
          saved={limitsSaved}
          draft={limitsDraft}
          stale={effectiveStale()}
          blocked={props.blocked}
          onLocalStale={() => localStale.set(true)}
          onSavingChange={saving.set}
          close={props.close}
        />
      </If>
      <ToastViewport inDialog />
    </Dialog>
  );
}
