import type { DesktopGateway, ModelLimits } from "../shell/GatewayTypes";
import { cleanup, computed, effect, Image, resource, type Resource, signal, type Signal, Text, token, View, type InputRef } from "nsh";
import { Button, Input, Select, Switch } from "nsh/base";
import { t } from "nsh/i18n";
import downIcon from "../../assets/mdi/chevron-down.svg";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";

export interface LimitsTarget {
  id: string;
  name: string;
  model?: string;
  version: string;
}

export interface LimitsActions {
  load: DesktopGateway["modelLimits"];
  save: (id: string, version: string, value: ModelLimits, dialogOpen: () => boolean) => Promise<boolean>;
}

const fields = [
  { id: "context", key: "contextWindowTokens" },
  { id: "output", key: "maxOutputTokens" },
] as const;
const GLOBAL_CONTEXT_SENTINEL = "__global__";
const MODEL_DEFAULT_EFFORT_SENTINEL = "__default__";
const CONTEXT_PRESETS = [
  { value: "200k", label: "200K", tokens: 200_000 },
  { value: "356k", label: "356K", tokens: 356_000 },
  { value: "500k", label: "500K", tokens: 500_000 },
  { value: "800k", label: "800K", tokens: 800_000 },
  { value: "1m", label: "1M", tokens: 1_000_000 },
] as const;
const NAMED_EFFORTS = [
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "Extra High" },
  { value: "max", label: "Max" },
] as const;
type LimitsStringField = "displayName" | "contextWindowTokens" | "maxOutputTokens" | "defaultContext" | "defaultEffort";

const buttonClass = "h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const selectPopupClass = "max-h-64 rounded-lg border border-border bg-card p-1 shadow-md";
const selectItemClass = "h-7 justify-center rounded-md px-2 text-xs text-foreground focus:bg-muted selected:bg-accent selected:focus:bg-accent selected:text-primary";
const switchClass = "rounded-full disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const switchTrackClass = "h-5 w-9 rounded-full bg-muted-foreground p-0.5 checked:bg-action";
const switchThumbClass = "size-4 rounded-full bg-white checked:translate-x-4";

function parseWindowTokens(raw: string): number | undefined {
  if (!raw || /[^0-9]/.test(raw)) return undefined;
  const tokens = Number(raw);
  return tokens >= 1 && tokens <= 2_147_483_647 ? tokens : undefined;
}

function formatContextTokens(tokens: number): string {
  if (tokens >= 1_000_000 && tokens % 1_000_000 === 0) return `${tokens / 1_000_000}M`;
  if (tokens >= 1_000 && tokens % 1_000 === 0) return `${tokens / 1_000}K`;
  return String(tokens);
}

function formatContextPresetLabel(value: string): string {
  const lower = value.trim().toLowerCase();
  const preset = CONTEXT_PRESETS.find(item => item.value === lower);
  if (preset) return preset.label;
  const numeric = parseWindowTokens(lower);
  if (numeric != null) return formatContextTokens(numeric);
  return value;
}

function formatEffortLabel(value: string): string {
  const lower = value.trim().toLowerCase();
  if (lower === "none") return t("limits.effortOff");
  const named = NAMED_EFFORTS.find(item => item.value === lower);
  return named ? named.label : value;
}

function contextPresetItems(value: ModelLimits | undefined) {
  const windowTokens = parseWindowTokens(value?.contextWindowTokens ?? "");
  const items: { value: string; title: string }[] = [
    { value: GLOBAL_CONTEXT_SENTINEL, title: t("limits.followGlobal") },
  ];
  for (const preset of CONTEXT_PRESETS) {
    if (windowTokens == null || preset.tokens <= windowTokens) {
      items.push({ value: preset.value, title: preset.label });
    }
  }
  if (windowTokens != null && !CONTEXT_PRESETS.some(preset => preset.tokens === windowTokens)) {
    items.push({ value: String(windowTokens), title: `${formatContextTokens(windowTokens)} (Custom)` });
  }
  const selected = value?.defaultContext?.trim().toLowerCase() ?? "";
  if (selected && !items.some(item => item.value === selected)) {
    items.push({ value: selected, title: t("limits.presetFallback", { value: formatContextPresetLabel(selected) }) });
  }
  return items;
}

function effortPresetItems(value: ModelLimits | undefined) {
  const items: { value: string; title: string }[] = [
    { value: MODEL_DEFAULT_EFFORT_SENTINEL, title: t("limits.modelDefault") },
    { value: "none", title: t("limits.effortOff") },
  ];
  const allowed = value?.supportedEfforts;
  const named = allowed && allowed.length > 0
    ? NAMED_EFFORTS.filter(item => allowed.includes(item.value))
    : NAMED_EFFORTS;
  for (const effort of named) {
    items.push({ value: effort.value, title: effort.label });
  }
  const selected = value?.defaultEffort?.trim().toLowerCase() ?? "";
  if (selected && !items.some(item => item.value === selected)) {
    items.push({ value: selected, title: t("limits.presetFallback", { value: formatEffortLabel(selected) }) });
  }
  return items;
}

export function limitsIssue(error: unknown) {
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

export function LimitsPanel(props: {
  target: LimitsTarget;
  limits: LimitsActions;
  saved?: Resource<ModelLimits>;
  draft?: Signal<ModelLimits | undefined>;
  stale: boolean;
  blocked?: boolean;
  onLocalStale?: () => void;
  onSavingChange?: (saving: boolean) => void;
  close: () => void;
}) {
  const { id, version } = props.target;
  const saved = props.saved ?? resource(() => props.limits.load(id, version));
  const draft = props.draft ?? signal<ModelLimits | undefined>(undefined);
  const current = () => draft() ?? saved();
  const toast = useToast();
  const attempted = signal(false);
  const attemptTick = signal(0);
  const saving = signal(false);
  const saveError = signal<ReturnType<typeof limitsIssue> | "limits.saveFailed">();
  const loadIssue = () => limitsIssue(saved.error());
  const stale = () => props.stale || loadIssue() === "limits.stale" || saveError() === "limits.stale";
  const locked = () => saving() || stale() || !!props.blocked;
  const invalid = computed(() => {
    const value = current();
    return value && attempted() && !stale() ? validate(value) : undefined;
  });
  const inputs: Partial<Record<typeof fields[number]["id"], InputRef>> = {};
  let active = true;
  effect(() => { props.onSavingChange?.(saving()); });
  effect(() => {
    attemptTick();
    if (stale()) {
      toast.show({
        id: "limits-form",
        testID: "limits-stale",
        tone: "error",
        message: () => t("limits.stale"),
        timeout: null,
      });
      return;
    }
    if (!saved() && saved.state() === "errored") {
      toast.show({
        id: "limits-form",
        testID: "limits-load-error",
        tone: "error",
        message: () => t(loadIssue() ?? "limits.loadFailed"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    const issue = invalid();
    if (issue) {
      toast.show({
        id: "limits-form",
        testID: "limits-invalid",
        tone: "error",
        message: () => t(issue.message),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    const error = saveError();
    if (error) {
      toast.show({
        id: "limits-form",
        testID: "limits-save-error",
        tone: "error",
        message: () => t(error),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    toast.clear("limits-form");
  });
  cleanup(() => {
    active = false;
    props.onSavingChange?.(false);
    toast.clear("limits-form");
  });

  function change(key: LimitsStringField, text: string) {
    const value = current();
    if (!active || !value || locked()) return;
    saveError.set(undefined);
    draft.set({ ...value, [key]: text });
  }

  const fastEnabled = () => current()?.fast !== false;
  const defaultFastEnabled = () => fastEnabled() && current()?.defaultFast === true;

  function changeFast(enabled: boolean) {
    const value = current();
    if (!active || !value || locked()) return;
    saveError.set(undefined);
    draft.set({ ...value, fast: enabled, defaultFast: enabled ? defaultFastEnabled() : false });
  }

  function changeDefaultFast(enabled: boolean) {
    const value = current();
    if (!active || !value || locked() || !fastEnabled()) return;
    saveError.set(undefined);
    draft.set({ ...value, fast: true, defaultFast: enabled });
  }

  const contextItems = computed(() => contextPresetItems(current()));
  const selectedContextValue = () => current()?.defaultContext?.trim().toLowerCase() || GLOBAL_CONTEXT_SENTINEL;
  const contextLabel = () => contextItems().find(item => item.value === selectedContextValue())?.title ?? t("limits.followGlobal");

  const effortItems = computed(() => effortPresetItems(current()));
  const selectedEffortValue = () => current()?.defaultEffort?.trim().toLowerCase() || MODEL_DEFAULT_EFFORT_SENTINEL;
  const effortLabel = () => effortItems().find(item => item.value === selectedEffortValue())?.title ?? t("limits.modelDefault");
  const selectTriggerClass = () => `h-8 min-w-0 flex-row items-center gap-2 rounded-lg border border-input px-2.5 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary ${
    locked()
      ? "cursor-default bg-muted opacity-50"
      : "cursor-pointer bg-background hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16]"
  }`;

  async function save() {
    const value = current();
    if (!active || !value || locked()) return;
    attempted.set(true);
    attemptTick.update(count => count + 1);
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
      if (failure === "limits.stale") props.onLocalStale?.();
      saveError.set(failure);
      saving.set(false);
    } else props.close();
  }

  return (
    <>
      <View selectable class="gap-3 px-[18px] py-3.5">
        <If when={!saved() && !stale()}>
          <If when={saved.state() === "errored"} else={
            <Text testID="limits-loading" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("limits.loading")}</Text>
          }>
            <View class="flex-row items-center justify-end">
              <Button testID="limits-retry" style={{ userSelect: "none" }} onPress={saved.refetch} disabled={!!props.blocked} class={buttonClass}>
                <Text class="text-[13px] font-medium text-foreground">{t("nav.retry")}</Text>
              </Button>
            </View>
          </If>
        </If>
        <If when={saved()}>
          <View class="gap-1">
            <Text class="text-xs font-medium text-foreground">{t("limits.displayName")}</Text>
            <Input
              testID="limits-display-name"
              accessibilityLabel={t("limits.displayName")}
              placeholder={props.target.model || props.target.name}
              value={current()?.displayName ?? ""}
              disabled={locked()}
              autoCorrect={false}
              autoCapitalize="none"
              autoComplete="off"
              onKeyPress={({ key }) => { if (key === "Escape" && active && !saving()) props.close(); }}
              onChange={({ value }) => change("displayName", value)}
              class="h-8 min-w-0 rounded-lg border border-input bg-background px-2.5 text-[13px] text-foreground focus:border-primary disabled:bg-muted"
            />
            <Text testID="limits-display-name-hint" class="text-[11px] text-muted-foreground">{t("limits.displayNameHint")}</Text>
          </View>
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
          <View class="flex-row gap-2.5">
            <View class="min-w-0 flex-1 gap-1">
              <Text class="text-xs font-medium text-foreground">{t("limits.defaultContext")}</Text>
              <Select
                accessibilityLabel={t("limits.defaultContext")}
                disabled={locked()}
                items={contextItems()}
                value={selectedContextValue()}
                onChange={({ value }) => {
                  if (value == null) return;
                  change("defaultContext", value === GLOBAL_CONTEXT_SENTINEL ? "" : value);
                }}
                cover={false}
                offset={4}
                popupClass={selectPopupClass}
                itemClass={selectItemClass}
                trigger={
                  <View testID="limits-default-context" class={selectTriggerClass()}>
                    <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{contextLabel()}</Text>
                    <Image src={downIcon} class="size-3.5 shrink-0" style={{ tintColor: token("muted-foreground") }} />
                  </View>
                }
              />
            </View>
            <View class="min-w-0 flex-1 gap-1">
              <Text class="text-xs font-medium text-foreground">{t("limits.defaultEffort")}</Text>
              <Select
                accessibilityLabel={t("limits.defaultEffort")}
                disabled={locked()}
                items={effortItems()}
                value={selectedEffortValue()}
                onChange={({ value }) => {
                  if (value == null) return;
                  change("defaultEffort", value === MODEL_DEFAULT_EFFORT_SENTINEL ? "" : value);
                }}
                cover={false}
                offset={4}
                popupClass={selectPopupClass}
                itemClass={selectItemClass}
                trigger={
                  <View testID="limits-default-effort" class={selectTriggerClass()}>
                    <Text class="min-w-0 flex-1 truncate text-xs text-foreground">{effortLabel()}</Text>
                    <Image src={downIcon} class="size-3.5 shrink-0" style={{ tintColor: token("muted-foreground") }} />
                  </View>
                }
              />
            </View>
          </View>
          <View class="flex-row gap-2.5">
            <View class={`h-8 min-w-0 flex-1 flex-row items-center justify-between gap-2 rounded-lg border border-input px-2.5 ${locked() ? "bg-muted" : "bg-background"}`}>
              <Text class="min-w-0 flex-1 truncate text-xs font-medium text-foreground">{t("limits.fast")}</Text>
              <Switch
                testID="limits-fast"
                checked={fastEnabled()}
                disabled={locked()}
                accessibilityLabel={t("limits.fast")}
                onChange={({ checked }) => changeFast(checked)}
                hitSlop={5}
                class={switchClass}
                trackClass={switchTrackClass}
                thumbClass={switchThumbClass}
              />
            </View>
            <View class={`h-8 min-w-0 flex-1 flex-row items-center justify-between gap-2 rounded-lg border border-input px-2.5 ${locked() || !fastEnabled() ? "bg-muted" : "bg-background"}`}>
              <Text class={`min-w-0 flex-1 truncate text-xs font-medium ${fastEnabled() ? "text-foreground" : "text-muted-foreground"}`}>{t("limits.defaultFast")}</Text>
              <Switch
                testID="limits-default-fast"
                checked={defaultFastEnabled()}
                disabled={locked() || !fastEnabled()}
                accessibilityLabel={t("limits.defaultFast")}
                onChange={({ checked }) => changeDefaultFast(checked)}
                hitSlop={5}
                class={switchClass}
                trackClass={switchTrackClass}
                thumbClass={switchThumbClass}
              />
            </View>
          </View>
          <Text testID="limits-hint" class="text-xs text-muted-foreground">{t("limits.hint")}</Text>
        </If>
      </View>
      <View class="flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <View selectable class="min-w-0 flex-1">
          <Text testID="limits-scope" class="text-xs text-muted-foreground">{t("limits.scope")}</Text>
        </View>
        <Button testID="limits-cancel" onPress={props.close} disabled={saving()} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="limits-save" onPress={save} disabled={!saved() || locked()}
          class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
    </>
  );
}
