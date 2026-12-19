import type { Gateway, ModelPricing } from "cursor-byok/native";
import { cleanup, computed, resource, signal, Text, View, type InputRef } from "nsh";
import { Button, Dialog, Input, Radio, RadioGroup, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";

export interface PricingActions {
  load: Gateway["modelPricing"];
  save: (id: string, value: ModelPricing, dialogOpen: () => boolean) => Promise<boolean>;
}

export interface PricingTarget {
  id: string;
  name: string;
}

const modes = ["inherit", "unknown", "custom"] as const;
const fields = ["input", "output", "cacheRead", "cacheWrite"] as const;
const maxPrice = Number.MAX_VALUE / 2 ** 63 / fields.length;
const buttonClass = "h-8 shrink-0 items-center justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

function validPrice(text: string) {
  if (!/^[0-9]+(?:\.[0-9]+)?$/.test(text)) return false;
  const value = Number(text);
  return value <= maxPrice && (value > 0 || !/[1-9]/.test(text));
}

export function ModelPricingForm(props: { target: PricingTarget; pricing: PricingActions; close: () => void }) {
  const { id, name } = props.target;
  async function load() {
    const { modelOverride, inherited } = await props.pricing.load(id);
    return { current: modelOverride ?? inherited, inherited };
  }
  return <PricingDialog model={name} load={load} save={(value, dialogOpen) => props.pricing.save(id, value, dialogOpen)} close={props.close} />;
}

export function PricingDialog(props: {
  model?: string;
  load: () => Promise<{ current: ModelPricing; inherited?: ModelPricing; missing?: boolean }>;
  save: (value: ModelPricing, dialogOpen: () => boolean) => Promise<boolean>;
  blocked?: boolean;
  close: () => void;
}) {
  const isGlobal = props.model === undefined;
  const title = () => props.model === undefined ? t("pricing.global") : t("pricing.edit", { name: props.model });
  const saved = resource(() => props.load());
  const draft = signal<ModelPricing>();
  const saving = signal(false);
  const saveFailed = signal(false);
  const attempted = signal(false);
  const current = () => draft() ?? saved()?.current;
  const mode = () => current()?.mode;
  const prices = () => mode() === "custom" ? current() : mode() === "inherit" ? saved()?.inherited : undefined;
  const invalid = computed(() => mode() === "custom" ? fields.find(field => !validPrice(current()![`${field}PerMillion`])) : undefined);
  const inputs: Partial<Record<typeof fields[number], InputRef>> = {};
  let active = true;
  cleanup(() => { active = false; });

  function hint() {
    if (mode() === "custom") return t("pricing.customHint");
    if (mode() === "unknown") return t("pricing.unknownHint");
    return prices()?.inputPerMillion === "" ? t("pricing.noGlobal") : t("pricing.inheritHint");
  }

  function change(patch: Partial<ModelPricing>) {
    const value = current();
    if (!value || saving()) return;
    if (patch.mode) attempted.set(false);
    saveFailed.set(false);
    draft.set({ ...value, ...patch });
  }

  async function save() {
    const value = current();
    if (!active || !value || saving() || props.blocked) return;
    attempted.set(true);
    const field = invalid();
    if (field) {
      inputs[field]?.focus();
      return;
    }
    saving.set(true);
    saveFailed.set(false);
    const success = await props.save(value.mode === "custom" ? value : {
      mode: value.mode, inputPerMillion: "", outputPerMillion: "", cacheReadPerMillion: "", cacheWritePerMillion: "",
    }, () => active);
    if (!active) return;
    if (success) props.close();
    else {
      saveFailed.set(true);
      saving.set(false);
    }
  }

  return (
    <Dialog accessibilityLabel={title()} animation="fade" backdropTestID="pricing-backdrop" backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()} closeOnEscape={!saving()} onOpenChange={props.close}
      class="m-auto w-[90%] max-w-[620px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="truncate text-sm font-semibold text-foreground" tooltip={
          <Tooltip class="max-w-[440px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
            <Text class="text-xs text-foreground">{title()}</Text>
          </Tooltip>
        }>{title()}</Text>
      </View>
      <View class="gap-3 px-[18px] py-3.5">
        <If when={saved()} else={
          <If when={saved.state() === "errored"} else={
            <Text testID="pricing-loading" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{isGlobal ? t("pricing.globalLoading") : t("pricing.loading")}</Text>
          }>
            <View class="flex-row items-center gap-2">
              <Text testID="pricing-load-error" role="alert" class="min-w-0 flex-1 text-xs text-destructive">{isGlobal ? t("pricing.globalLoadFailed") : t("pricing.loadFailed")}</Text>
              <Button testID="pricing-retry" onPress={saved.refetch} disabled={!!props.blocked} class={buttonClass}>
                <Text class="text-[13px] font-medium text-foreground">{t("nav.retry")}</Text>
              </Button>
            </View>
          </If>
        }>
          <View class="flex-row items-center justify-between gap-2">
            <If when={!isGlobal} else={
              <Text testID="global-pricing-hint" class="min-w-0 flex-1 text-xs text-muted-foreground">{t("pricing.globalHint")}</Text>
            }>
              <RadioGroup axis="horizontal" accessibilityLabel={t("pricing.action")} class="flex-row gap-0.5 rounded-[9px] border border-border bg-capsule p-0.5">
                <Each of={modes}>{option => {
                  const selected = () => mode() === option();
                  return (
                    <Radio testID={`pricing-${option()}`} accessibilityLabel={t(`pricing.${option()}`)} checked={selected()} disabled={saving()}
                      onChange={({ checked }) => { if (checked) change({ mode: option() }); }}
                      class={`h-6 items-center justify-center rounded-[7px] px-[9px] focus-visible:ring-2 focus-visible:ring-primary disabled:opacity-50 ${selected() ? "bg-selected shadow-sm" : "hover:bg-muted"}`}>
                      <Text class={selected() ? "text-xs font-semibold text-foreground" : "text-xs font-medium text-muted-foreground"}>{t(`pricing.${option()}`)}</Text>
                    </Radio>
                  );
                }}</Each>
              </RadioGroup>
            </If>
            <Text testID="pricing-unit" class="shrink-0 text-xs font-medium text-muted-foreground">{t("pricing.unit")}</Text>
          </View>
          <If when={saved()?.missing}>
            <Text testID="global-pricing-missing" accessibilityLiveRegion="polite" class="text-xs font-medium text-foreground">{t("pricing.globalMissing")}</Text>
          </If>
          <View class="flex-row gap-2.5">
            <Each of={fields}>{field => {
              const key = () => `${field()}PerMillion` as const;
              const invalidField = () => attempted() && mode() === "custom" && !validPrice(current()![key()]);
              return (
                <View class="min-w-0 flex-1 gap-1">
                  <Text class="text-xs font-medium text-foreground">{t(`pricing.${field()}`)}</Text>
                  <Input testID={`pricing-${field()}`} ref={input => { inputs[field()] = input; }}
                    accessibilityLabel={`${t(`pricing.${field()}`)} · ${t("pricing.unit")}`} accessibilityState={{ invalid: invalidField() }}
                    value={prices()?.[key()] ?? ""} placeholder={mode() === "custom" ? "" : "—"} disabled={saving() || mode() !== "custom"}
                    keyboardType="decimal-pad" autoCorrect={false} autoCapitalize="none" autoComplete="off"
                    onKeyPress={({ key }) => { if (key === "Escape" && active && !saving()) props.close(); }}
                    onChange={({ value }) => change({ [key()]: value })}
                    class={`h-8 min-w-0 rounded-lg border bg-background px-2.5 text-[13px] tabular-nums text-foreground disabled:bg-muted placeholder:text-muted-foreground ${invalidField() ? "border-destructive" : "border-input focus:border-primary"}`} />
                </View>
              );
            }}</Each>
          </View>
          <If when={attempted() && invalid()} else={
            <Text testID="pricing-hint" class="text-xs text-muted-foreground">{hint()}</Text>
          }>
            <Text testID="pricing-invalid" role="alert" class="text-xs text-destructive">{t("pricing.invalid")}</Text>
          </If>
          <If when={saveFailed()}>
            <Text testID="pricing-save-error" role="alert" class="text-xs text-destructive">{isGlobal ? t("pricing.globalSaveFailed") : t("pricing.saveFailed")}</Text>
          </If>
        </If>
      </View>
      <View class="flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <Text testID="pricing-scope" class="min-w-0 flex-1 text-xs text-muted-foreground">{isGlobal ? t("pricing.globalScope") : t("pricing.scope")}</Text>
        <Button testID="pricing-cancel" onPress={props.close} disabled={saving()} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="pricing-save" onPress={save} disabled={!saved() || saving() || !!props.blocked}
          class="h-8 shrink-0 justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
    </Dialog>
  );
}
