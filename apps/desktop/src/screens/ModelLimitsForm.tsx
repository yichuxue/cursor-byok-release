import type { Gateway, ModelLimits } from "cursor-byok/native";
import { cleanup, computed, resource, signal, Text, View, type InputRef } from "nsh";
import { Button, Dialog, Input, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";

export interface LimitsTarget {
  id: string;
  name: string;
  version: string;
}

export interface LimitsActions {
  load: Gateway["modelLimits"];
  save: (id: string, version: string, value: ModelLimits, dialogOpen: () => boolean) => Promise<boolean>;
}

const fields = [
  { id: "context", key: "contextWindowTokens" },
  { id: "output", key: "maxOutputTokens" },
] as const;
const buttonClass = "h-8 shrink-0 items-center justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

function limitsIssue(error: unknown) {
  switch (error instanceof Error ? error.message : error) {
    case "model limits conflict": return "limits.conflict" as const;
    case "model limits changed": return "limits.stale" as const;
  }
}

function validate(value: ModelLimits) {
  for (const field of fields) {
    const text = value[field.key];
    if (text === "") continue;
    const tokens = Number(text);
    if (/[^0-9]/.test(text) || tokens < 1 || tokens > 2_147_483_647) {
      return { field: field.id, message: "limits.invalid" } as const;
    }
  }
  const { contextWindowTokens, maxOutputTokens } = value;
  if (contextWindowTokens && maxOutputTokens && Number(maxOutputTokens) > Number(contextWindowTokens)) {
    return { field: "output", message: "limits.exceeds" } as const;
  }
}

export function ModelLimitsForm(props: { target: LimitsTarget; limits: LimitsActions; stale: boolean; close: () => void }) {
  const { id, name, version } = props.target;
  const title = () => t("limits.edit", { name });
  const saved = resource(() => props.limits.load(id, version));
  const draft = signal<ModelLimits>();
  const current = () => draft() ?? saved();
  const attempted = signal(false);
  const saving = signal(false);
  const saveError = signal<ReturnType<typeof limitsIssue> | "limits.saveFailed">();
  const loadIssue = () => limitsIssue(saved.error());
  const stale = () => props.stale || loadIssue() === "limits.stale" || saveError() === "limits.stale";
  const locked = () => saving() || stale();
  const invalid = computed(() => {
    const value = current();
    return value && attempted() && !stale() ? validate(value) : undefined;
  });
  const inputs: Partial<Record<typeof fields[number]["id"], InputRef>> = {};
  let active = true;
  cleanup(() => { active = false; });

  function change(key: keyof ModelLimits, text: string) {
    const value = current();
    if (!active || !value || locked()) return;
    saveError.set(undefined);
    draft.set({ ...value, [key]: text });
  }

  async function save() {
    const value = current();
    if (!active || !value || locked()) return;
    attempted.set(true);
    const issue = invalid();
    if (issue) {
      inputs[issue.field]?.focus();
      return;
    }
    saving.set(true);
    saveError.set(undefined);
    let failure: ReturnType<typeof saveError>;
    try {
      if (!await props.limits.save(id, version, value, () => active)) failure = "limits.saveFailed";
    } catch (error) {
      failure = limitsIssue(error) ?? "limits.saveFailed";
    }
    if (!active) return;
    if (failure) {
      saveError.set(failure);
      saving.set(false);
    } else props.close();
  }

  return (
    <Dialog accessibilityLabel={title()} animation="fade" backdropTestID="limits-backdrop" backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()} closeOnEscape={!saving()} onOpenChange={props.close}
      class="m-auto w-[90%] max-w-[620px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="border-b border-border bg-muted/50 px-[18px] py-3">
        <Text testID="limits-title" role="header" class="truncate text-sm font-semibold text-foreground" tooltip={
          <Tooltip class="max-w-[440px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
            <Text class="text-xs text-foreground">{title()}</Text>
          </Tooltip>
        }>{title()}</Text>
      </View>
      <View class="gap-3 px-[18px] py-3.5">
        <If when={!saved() && !stale()}>
          <If when={saved.state() === "errored"} else={
            <Text testID="limits-loading" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("limits.loading")}</Text>
          }>
            <View class="flex-row items-center gap-2">
              <Text testID="limits-load-error" role="alert" class="min-w-0 flex-1 text-xs text-destructive">
                {t(loadIssue() ?? "limits.loadFailed")}
              </Text>
              <Button testID="limits-retry" onPress={saved.refetch} class={buttonClass}>
                <Text class="text-[13px] font-medium text-foreground">{t("nav.retry")}</Text>
              </Button>
            </View>
          </If>
        </If>
        <If when={saved()}>
          <View class="flex-row gap-2.5">
            <Each of={fields}>{field => {
              const invalidField = () => invalid()?.field === field().id;
              const label = () => t(`limits.${field().id}`);
              return (
                <View class="min-w-0 flex-1 gap-1">
                  <Text class="text-xs font-medium text-foreground">{label()}</Text>
                  <Input testID={`limits-${field().id}`} ref={input => { inputs[field().id] = input; }}
                    accessibilityLabel={label()} accessibilityState={{ invalid: invalidField() }}
                    value={current()?.[field().key] ?? ""} disabled={locked()} keyboardType="number-pad"
                    autoCorrect={false} autoCapitalize="none" autoComplete="off"
                    onKeyPress={({ key }) => { if (key === "Escape" && active && !saving()) props.close(); }}
                    onChange={({ value }) => change(field().key, value)}
                    class={`h-8 min-w-0 rounded-lg border bg-background px-2.5 text-[13px] tabular-nums text-foreground disabled:bg-muted ${invalidField() ? "border-destructive" : "border-input focus:border-primary"}`} />
                </View>
              );
            }}</Each>
          </View>
          <If when={invalid()} else={
            <Text testID="limits-hint" class="text-xs text-muted-foreground">{t("limits.hint")}</Text>
          }>
            {issue => <Text testID="limits-invalid" role="alert" class="text-xs text-destructive">{t(issue().message)}</Text>}
          </If>
          <If when={stale() ? undefined : saveError()}>
            {error => <Text testID="limits-save-error" role="alert" class="text-xs text-destructive">{t(error())}</Text>}
          </If>
        </If>
        <If when={stale()}>
          <Text testID="limits-stale" role="alert" class="text-xs text-destructive">{t("limits.stale")}</Text>
        </If>
      </View>
      <View class="flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <Text testID="limits-scope" class="min-w-0 flex-1 text-xs text-muted-foreground">{t("limits.scope")}</Text>
        <Button testID="limits-cancel" onPress={props.close} disabled={saving()} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="limits-save" onPress={save} disabled={!saved() || locked()}
          class="h-8 shrink-0 justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
    </Dialog>
  );
}
