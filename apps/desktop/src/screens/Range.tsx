import type { CallScope, Snapshot } from "../shell/GatewayTypes";
import { cleanup, computed, effect, List, signal, Text, View } from "nsh";
import { Button, Checkbox, Input, Popover, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";

const presets = ["hour", "today", "tenMinutes", "week", "month"] as const;
const hour = 3_600_000;
const day = 24 * hour;

export type DatedScope = CallScope & { startMs: number; endMs: number };

export type RangeFilter =
  | { preset: typeof presets[number] }
  | ({ preset: "custom" } & DatedScope);

export function rangeBounds(filter: RangeFilter, now: number): [number, number] {
  if (filter.preset === "custom") return [filter.startMs, filter.endMs];
  const local = new Date(now);
  const midnight = local.setHours(0, 0, 0, 0);
  const lastDay = new Date(local.getFullYear(), local.getMonth(), 0).getDate();
  const starts = {
    hour: now - hour,
    today: midnight,
    tenMinutes: now - 600_000,
    week: now - 7 * day,
    month: local.setMonth(local.getMonth() - 1, Math.min(local.getDate(), lastDay)),
  };
  const start = Math.max(0, starts[filter.preset]);
  return [start, Math.max(start + 1, now)];
}

export function formatTime(ms: number) {
  const date = new Date(ms);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function parseTime(input: string) {
  const text = input.trim();
  const match = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2})$/.exec(text);
  if (!match) return;
  const [, year, month, date, hours, minutes] = match.map(Number);
  const ms = new Date(year, month - 1, date, hours, minutes).getTime();
  if (formatTime(ms) === text) return ms;
}

export function rangeModelLabels(rows: Snapshot["models"]) {
  const seen = new Set<string>();
  const repeated = new Set<string>();
  for (const row of rows) {
    if (seen.has(row.name)) repeated.add(row.name);
    seen.add(row.name);
  }
  return new Map(rows.map(row => {
    const identity = repeated.has(row.name) ? [row.id, URL.parse(row.origin)?.host] : [];
    const label = [...identity, row.name, row.model !== row.name ? row.model : ""].filter(Boolean).join(" · ");
    return [row.id, label];
  }));
}

function timeField(ms?: number | null) {
  return { text: ms == null ? "" : formatTime(ms), ms: ms ?? undefined };
}

type RangeTarget =
  | { page: "overview"; scope: DatedScope; select: (scope: DatedScope) => void }
  | { page: "calls"; scope?: CallScope | null; select: (scope: CallScope) => void };

export function CustomRange(props: RangeTarget & { models: Snapshot["models"]; close: () => void }) {
  const toast = useToast();
  const start = signal(timeField(props.scope?.startMs));
  const end = signal(timeField(props.scope?.endMs));
  const models = signal(props.scope?.modelIds ?? []);
  const labels = computed(() => rangeModelLabels(props.models));
  const unavailable = computed(() => models().filter(id => !labels().has(id)));
  const choices = computed(() => [...unavailable(), ...labels().keys()]);
  const datesEmpty = () => !start().text.trim() && !end().text.trim();
  const modelsOnly = () => props.page === "calls" && datesEmpty() && models().length > 0;
  const bounds = computed(() => {
    const startMs = start().ms;
    const endMs = end().ms;
    if (startMs == null || endMs == null) return;
    if (startMs >= 0 && endMs > startMs && endMs - startMs <= 365 * day) return { startMs, endMs };
  });
  const rangeInvalid = () => !bounds() && (props.page === "overview" || !datesEmpty());

  effect(() => {
    if (rangeInvalid()) {
      toast.show({
        id: "range-invalid",
        testID: "range-invalid",
        tone: "error",
        message: () => t("range.invalid"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    } else {
      toast.clear("range-invalid");
    }
  });
  effect(() => {
    if (unavailable().length > 0) {
      toast.show({
        id: "range-scope-changed",
        testID: "range-scope-changed",
        tone: "error",
        message: () => t("log.scopeChanged"),
        timeout: null,
      });
    } else {
      toast.clear("range-scope-changed");
    }
  });
  cleanup(() => {
    toast.clear("range-invalid");
    toast.clear("range-scope-changed");
  });

  function apply(range = bounds()) {
    if (unavailable().length) return;
    if (range) props.select({ ...range, modelIds: models() });
    else if (props.page === "calls" && modelsOnly()) props.select({ modelIds: models() });
    else return;
    props.close();
  }

  function quick(hours: number) {
    const endMs = Date.now();
    const startMs = Math.max(0, endMs - hours * hour);
    if (props.page === "overview") return apply({ startMs, endMs });
    start.set(timeField(startMs));
    end.set(timeField(endMs));
  }

  return (
    <View class="gap-2.5">
      <View class="flex-row gap-0.5 self-start rounded-[9px] border border-border bg-capsule p-0.5">
        <Each of={[4, 24]}>
          {hours => (
            <Button
              testID={hours() === 4 ? "range-fourHours" : "range-day"}
              disabled={props.page === "overview" && unavailable().length > 0}
              onPress={() => quick(hours())}
              class="h-6 justify-center rounded-[7px] px-[9px] hover:bg-selected disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
            >
              <Text class="text-xs font-medium text-foreground">{hours() === 4 ? t("range.fourHours") : t("range.day")}</Text>
            </Button>
          )}
        </Each>
      </View>
      <Each of={[{ name: "start", field: start }, { name: "end", field: end }] as const}>
        {item => (
          <View class="gap-1">
            <Text class="text-xs text-muted-foreground">{t(`range.${item().name}`)}</Text>
            <Input
              testID={`range-${item().name}`}
              accessibilityLabel={t(`range.${item().name}`)}
              value={item().field().text}
              onChange={({ value }) => item().field.set({ text: value, ms: parseTime(value) })}
              placeholder="YYYY-MM-DD HH:mm"
              autoCorrect={false}
              autoCapitalize="none"
              class={`h-8 rounded-lg border bg-background px-2.5 text-[13px] tabular-nums text-foreground ${rangeInvalid() ? "border-destructive" : "border-border focus:border-primary"}`}
            />
          </View>
        )}
      </Each>
      <If when={choices().length > 0}>
        <View class="gap-1">
          <Text class="text-xs text-muted-foreground">{t("range.models")}</Text>
          <List testID="range-models" each={choices()} keyExtractor={id => id} estimatedItemSize={26}
            style={{ height: Math.min(3, choices().length) * 26 }}>
            {model => {
              const selected = () => models().includes(model());
              const name = () => labels().get(model()) ?? t("log.scopeUnavailable", { id: model() });
              return (
                <Checkbox
                  testID={`range-model-${model()}`} accessibilityLabel={name()}
                  checked={selected()}
                  onChange={({ checked }) => models.update(ids => checked ? [...ids, model()] : ids.filter(id => id !== model()))}
                  class="h-[26px] flex-row items-center gap-2 rounded-md px-1 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary"
                  indicatorClass="size-3.5 items-center justify-center rounded border border-input checked:border-action checked:bg-action"
                  indicator={<If when={selected()}><Text class="text-[10px] font-semibold text-primary-foreground">✓</Text></If>}
                >
                  <Text class="min-w-0 flex-1 truncate text-xs text-foreground" tooltip={
                    <Tooltip class="max-w-[460px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                      <Text class="text-xs text-foreground">{name()}</Text>
                    </Tooltip>
                  }>{name()}</Text>
                </Checkbox>
              );
            }}
          </List>
        </View>
      </If>
      <View class="flex-row justify-end gap-2 pt-1">
        <Button testID="range-cancel" onPress={props.close} class="h-7 cursor-pointer justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-xs font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="range-apply" onPress={() => apply()} disabled={(!bounds() && !modelsOnly()) || unavailable().length > 0}
          class="h-7 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-xs font-medium text-primary-foreground">{t("range.apply")}</Text>
        </Button>
      </View>
    </View>
  );
}

function capsule(active: boolean) {
  return `h-6 justify-center rounded-[7px] px-[9px] focus-visible:ring-2 focus-visible:ring-primary ${active ? "bg-selected shadow-sm" : "hover:bg-muted"}`;
}

function label(active: boolean) {
  return active ? "text-xs font-semibold text-foreground" : "text-xs font-medium text-muted-foreground";
}

export function RangeSelector(props: { filter: RangeFilter; displayed?: DatedScope; select: (value: RangeFilter) => void; models: Snapshot["models"] }) {
  const open = signal(false);
  const custom = () => open() || props.filter.preset === "custom";
  const scope = () => {
    const filter = props.filter;
    if (filter.preset === "custom") return filter;
    if (props.displayed) return props.displayed;
    const [startMs, endMs] = rangeBounds(filter, Date.now());
    return { startMs, endMs, modelIds: [] };
  };
  return (
    <View class="flex-row items-center gap-0.5 rounded-[9px] border border-border bg-capsule p-0.5">
      <Each of={presets}>
        {preset => {
          const active = () => props.filter.preset === preset();
          return (
            <Button testID={`range-${preset()}`} selected={active()} onPress={() => props.select({ preset: preset() })} class={capsule(active())}>
              <Text class={label(active())}>{t(`range.${preset()}`)}</Text>
            </Button>
          );
        }}
      </Each>
      <Popover
        open={open()}
        onOpenChange={event => open.set(event.open)}
        align="end"
        offset={5}
        popupClass="w-[300px] rounded-[10px] border border-border bg-card p-3.5 shadow-md"
        trigger={
          <View testID="range-custom" role="button" class={capsule(custom())}>
            <Text class={label(custom())}>{t("range.custom")}</Text>
          </View>
        }
      >
        <CustomRange page="overview" scope={scope()} models={props.models} close={() => open.set(false)}
          select={value => props.select({ preset: "custom", ...value })} />
      </Popover>
    </View>
  );
}
