import type { DesktopGateway, ModelPricing } from "../shell/GatewayTypes";
import { cleanup, computed, effect, type Resource, signal, type Signal, Text, View, type InputRef } from "nsh";
import { Button, Input, Radio, RadioGroup } from "nsh/base";
import { t } from "nsh/i18n";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";

export interface PricingActions {
  load: DesktopGateway["modelPricing"];
  save: (id: string, value: ModelPricing, dialogOpen: () => boolean) => Promise<boolean>;
}

export interface PricingTarget {
  id: string;
  name: string;
}

export type PricingData = {
  current: ModelPricing;
  inherited?: ModelPricing;
  missing?: boolean;
};

const modes = ["unknown", "custom"] as const;
const fields = ["input", "output", "cacheRead", "cacheWrite"] as const;
const maxPrice = Number.MAX_VALUE / 2 ** 63 / fields.length;
const buttonClass = "h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

function validPrice(text: string) {
  if (!/^[0-9]+(?:\.[0-9]+)?$/.test(text)) return false;
  const value = Number(text);
  return value <= maxPrice && (value > 0 || !/[1-9]/.test(text));
}

export function ModelPricingPanel(props: {
  target: PricingTarget;
  pricing: PricingActions;
  saved: Resource<PricingData>;
  draft?: Signal<ModelPricing | undefined>;
  stale?: boolean;
  blocked?: boolean;
  onSavingChange?: (saving: boolean) => void;
  close: () => void;
}) {
  const { id } = props.target;
  const toast = useToast();
  const saved = props.saved;
  const draft = props.draft ?? signal<ModelPricing | undefined>(undefined);
  const saving = signal(false);
  const saveFailed = signal(false);
  const attempted = signal(false);
  const attemptTick = signal(0);
  const stale = () => !!props.stale;
  const locked = () => saving() || stale() || !!props.blocked;
  const current = () => draft() ?? saved()?.current;
  const mode = () => current()?.mode === "custom" ? "custom" : "unknown";
  const prices = () => mode() === "custom" ? current() : undefined;
  const invalid = computed(() => mode() === "custom" ? fields.find(field => !validPrice(current()![`${field}PerMillion`])) : undefined);
  const inputs: Partial<Record<typeof fields[number], InputRef>> = {};
  let active = true;
  effect(() => { props.onSavingChange?.(saving()); });
  effect(() => {
    attemptTick();
    if (stale()) {
      toast.show({
        id: "pricing-form",
        testID: "pricing-stale",
        tone: "error",
        message: () => t("limits.stale"),
        timeout: null,
      });
      return;
    }
    if (!saved() && saved.state() === "errored") {
      toast.show({
        id: "pricing-form",
        testID: "pricing-load-error",
        tone: "error",
        message: () => t("pricing.loadFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    if (attempted() && invalid()) {
      toast.show({
        id: "pricing-form",
        testID: "pricing-invalid",
        tone: "error",
        message: () => t("pricing.invalid"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    if (saveFailed()) {
      toast.show({
        id: "pricing-form",
        testID: "pricing-save-error",
        tone: "error",
        message: () => t("pricing.saveFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    toast.clear("pricing-form");
  });
  cleanup(() => {
    active = false;
    props.onSavingChange?.(false);
    toast.clear("pricing-form");
  });

  function hint() {
    return mode() === "custom" ? t("pricing.customHint") : t("pricing.unknownHint");
  }

  function change(patch: Partial<ModelPricing>) {
    const value = current();
    if (!active || !value || locked()) return;
    if (patch.mode) attempted.set(false);
    saveFailed.set(false);
    draft.set({ ...value, ...patch });
  }

  async function save() {
    const value = current();
    if (!active || !value || locked()) return;
    attempted.set(true);
    attemptTick.update(count => count + 1);
    const field = invalid();
    if (field) {
      inputs[field]?.focus();
      return;
    }
    saving.set(true);
    saveFailed.set(false);
    let success = false;
    try {
      success = await props.pricing.save(id, mode() === "custom" ? value : {
        mode: "unknown", inputPerMillion: "", outputPerMillion: "", cacheReadPerMillion: "", cacheWritePerMillion: "",
      }, () => active);
    } catch {
      success = false;
    }
    if (!active) return;
    if (success) props.close();
    else {
      saveFailed.set(true);
      saving.set(false);
    }
  }

  return (
    <>
      <View selectable class="gap-3 px-[18px] py-3.5">
        <If when={!saved() && !stale()}>
          <If when={saved.state() === "errored"} else={
            <Text testID="pricing-loading" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("pricing.loading")}</Text>
          }>
            <View class="flex-row items-center justify-end">
              <Button testID="pricing-retry" style={{ userSelect: "none" }} onPress={saved.refetch} disabled={!!props.blocked} class={buttonClass}>
                <Text class="text-[13px] font-medium text-foreground">{t("nav.retry")}</Text>
              </Button>
            </View>
          </If>
        </If>
        <If when={saved()}>
          <View class="flex-row items-center justify-between gap-2">
            <RadioGroup axis="horizontal" accessibilityLabel={t("pricing.action")} style={{ userSelect: "none" }}
              class="flex-row gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5">
              <Each of={modes}>{option => {
                const selected = () => mode() === option();
                return (
                  <Radio testID={`pricing-${option()}`} accessibilityLabel={t(`pricing.${option()}`)} checked={selected()} disabled={locked()}
                    onChange={({ checked }) => { if (checked) change({ mode: option() }); }}
                    class={`group h-6 items-center justify-center rounded-[7px] border px-[9px] transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-50 ${
                      selected()
                        ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
                        : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.07] active:bg-foreground/[0.12]"
                    }`}>
                    <Text class={`text-xs font-medium transition-colors duration-150 ${
                      selected() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
                    }`}>{t(`pricing.${option()}`)}</Text>
                  </Radio>
                );
              }}</Each>
            </RadioGroup>
            <Text testID="pricing-unit" class="shrink-0 text-xs font-medium text-muted-foreground">{t("pricing.unit")}</Text>
          </View>
          <View class="flex-row gap-2.5">
            <Each of={fields}>{field => {
              const key = () => `${field()}PerMillion` as const;
              const invalidField = () => !stale() && attempted() && mode() === "custom" && !validPrice(current()![key()]);
              return (
                <View class="min-w-0 flex-1 gap-1">
                  <Text class="text-xs font-medium text-foreground">{t(`pricing.${field()}`)}</Text>
                  <Input testID={`pricing-${field()}`} ref={input => { inputs[field()] = input; }}
                    accessibilityLabel={`${t(`pricing.${field()}`)} · ${t("pricing.unit")}`} accessibilityState={{ invalid: invalidField() }}
                    value={prices()?.[key()] ?? ""} placeholder={mode() === "custom" ? "" : "—"} disabled={locked() || mode() !== "custom"}
                    keyboardType="decimal-pad" autoCorrect={false} autoCapitalize="none" autoComplete="off"
                    onKeyPress={({ key }) => { if (key === "Escape" && active && !saving()) props.close(); }}
                    onChange={({ value }) => change({ [key()]: value })}
                    class={`h-8 min-w-0 rounded-lg border bg-background px-2.5 text-[13px] tabular-nums text-foreground disabled:bg-muted placeholder:text-muted-foreground ${invalidField() ? "border-destructive" : "border-input focus:border-primary"}`} />
                </View>
              );
            }}</Each>
          </View>
          <Text testID="pricing-hint" class="text-xs text-muted-foreground">{hint()}</Text>
        </If>
      </View>
      <View class="flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <View selectable class="min-w-0 flex-1">
          <Text testID="pricing-scope" class="text-xs text-muted-foreground">{t("pricing.scope")}</Text>
        </View>
        <Button testID="pricing-cancel" onPress={props.close} disabled={saving()} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="pricing-save" onPress={save} disabled={!saved() || locked()}
          class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
    </>
  );
}
