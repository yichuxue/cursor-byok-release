import type { ChannelRow } from "cursor-byok/native";
import { cleanup, computed, List, signal, Text, View } from "nsh";
import { Button, Checkbox, Dialog, Input, Radio, RadioGroup, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import { protocolLabel } from "./ModelProtocol";

export type SaveModelBatch = (ids: string[], enabled: boolean, dialogOpen: () => boolean) => Promise<boolean>;

const buttonClass = "h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

export function ModelBatch(props: { channels: ChannelRow[]; blocked: boolean; save: SaveModelBatch; close: () => void }) {
  const original = props.channels;
  const labelCounts = new Map<string, number>();
  const rows = original.flatMap(channel => {
    const source = [channel.name, URL.parse(channel.baseUrl)?.host, protocolLabel(channel.protocol)].filter(Boolean).join(" · ");
    return channel.models.map(row => {
      const label = `${row.model} · ${source}`;
      labelCounts.set(label, (labelCounts.get(label) ?? 0) + 1);
      return { ...row, source, label, locked: row.model === channel.defaultModel };
    });
  });
  for (const row of rows) {
    if (labelCounts.get(row.label) !== 1) row.source = `${row.id} · ${row.source}`;
  }
  const enabledCount = rows.filter(row => row.selected).length;
  const enabled = signal(rows.some(row => row.selected && !row.locked) || enabledCount === rows.length);
  const search = signal("");
  const selected = signal(new Set<string>());
  const failed = signal(false);
  const saving = signal(false);
  const stale = computed(() => original.length !== props.channels.length || original.some((channel, index) => {
    const current = props.channels[index];
    return current !== channel && (current.id !== channel.id || current.defaultModel !== channel.defaultModel || current.name !== channel.name
      || current.baseUrl !== channel.baseUrl || current.protocol !== channel.protocol || current.useFullUrl !== channel.useFullUrl
      || current.models.length !== channel.models.length || channel.models.some((model, position) => {
        const latest = current.models[position];
        return latest.id !== model.id || latest.model !== model.model || latest.selected !== model.selected;
      }));
  }));
  const matches = computed(() => {
    const query = search().trim().toLowerCase();
    return rows.filter(row => row.selected === enabled() && (!query || row.model.toLowerCase().includes(query) || row.source.toLowerCase().includes(query)));
  });
  const selectable = computed(() => matches().filter(row => !row.locked).map(row => row.id));
  const all = () => selected().size > 0 && selected().size === selectable().length;
  const locked = () => saving() || stale();
  const canSave = () => !props.blocked && !locked() && selected().size > 0;
  let active = true;
  cleanup(() => { active = false; });

  function choose(ids: Set<string>) {
    if (locked()) return;
    failed.set(false);
    selected.set(ids);
  }

  function toggle(id: string, checked: boolean) {
    const next = new Set(selected());
    if (checked) next.add(id);
    else next.delete(id);
    choose(next);
  }

  async function save() {
    if (!active || !canSave()) return;
    saving.set(true);
    failed.set(false);
    const saved = await props.save([...selected()], !enabled(), () => active);
    if (!active) return;
    if (saved) props.close();
    else {
      failed.set(true);
      saving.set(false);
    }
  }

  return (
    <Dialog accessibilityLabel={t("modelBatch.title")} animation="fade" backdropTestID="batch-backdrop" backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()} closeOnEscape={!saving()} onOpenChange={props.close}
      class="m-auto h-[88%] max-h-[580px] w-[90%] max-w-[660px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="shrink-0 gap-2 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("modelBatch.title")}</Text>
        <Text class="text-xs text-muted-foreground">{t("modelBatch.hint")}</Text>
        <RadioGroup axis="horizontal" accessibilityLabel={t("modelBatch.title")} class="flex-row gap-1">
          <Each of={["enabled", "disabled"]}>{mode => {
            const showingEnabled = () => mode() === "enabled";
            const checked = () => showingEnabled() === enabled();
            const title = () => t(showingEnabled() ? "modelBatch.enabled" : "modelBatch.disabled", { count: String(showingEnabled() ? enabledCount : rows.length - enabledCount) });
            return (
              <Radio testID={`batch-${mode()}`} accessibilityLabel={title()} checked={checked()} disabled={locked()}
                onChange={({ checked }) => { if (checked) { choose(new Set()); enabled.set(showingEnabled()); } }}
                class={`h-8 justify-center rounded-lg border px-3 focus-visible:ring-2 focus-visible:ring-primary ${checked() ? "border-primary bg-primary/10" : "border-border hover:bg-muted"}`}>
                <Text class="text-xs font-medium tabular-nums text-foreground">{title()}</Text>
              </Radio>
            );
          }}</Each>
        </RadioGroup>
        <View class="flex-row items-center gap-2">
          <Input testID="batch-search" value={search()} accessibilityLabel={t("models.search")} placeholder={t("models.search")}
            autoCapitalize="none" autoCorrect={false} disabled={locked()} onChange={({ value }) => { choose(new Set()); search.set(value); }}
            class="h-8 min-w-0 flex-1 rounded-lg border border-input bg-background px-2.5 text-[13px] text-foreground placeholder:text-muted-foreground focus:border-primary" />
          <Button testID="batch-select" disabled={locked() || !selectable().length} onPress={() => choose(new Set(all() ? [] : selectable()))} class={buttonClass}>
            <Text class="text-xs font-medium text-foreground">{t(all() ? "modelBatch.clear" : "modelBatch.all")}</Text>
          </Button>
        </View>
      </View>
      <If when={matches().length > 0} else={
        <View class="min-h-0 flex-1 items-center justify-center">
          <Text testID="batch-empty" class="text-[13px] text-muted-foreground">{t("models.noResults")}</Text>
        </View>
      }>
        <List testID="batch-list" each={matches()} keyExtractor={row => row.id} estimatedItemSize={50} class="min-h-0 flex-1">
          {row => {
            const checked = () => selected().has(row().id);
            const name = () => `${row().model} · ${row().source}`;
            return (
              <Checkbox testID={`batch-model-${row().id}`} accessibilityLabel={name()} disabled={row().locked || locked()} checked={checked()}
                onChange={({ checked }) => toggle(row().id, checked)}
                class="h-[50px] flex-row items-center gap-2.5 border-b border-border px-[18px] hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-primary"
                indicatorClass="size-4 items-center justify-center rounded border border-input checked:border-action checked:bg-action"
                indicator={<If when={checked()}><Text class="text-[10px] font-semibold text-primary-foreground">✓</Text></If>}>
                <View class="min-w-0 flex-1 gap-0.5" tooltip={
                  <Tooltip class="max-w-[420px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                    <Text class="text-xs text-foreground">{name()}</Text>
                  </Tooltip>
                }>
                  <Text class="truncate text-[13px] font-medium text-foreground">{row().model}</Text>
                  <Text class="truncate text-xs text-muted-foreground">{row().source}</Text>
                </View>
                <If when={row().locked}><Text class="shrink-0 text-xs font-medium text-primary">{t("models.defaultModel")}</Text></If>
              </Checkbox>
            );
          }}
        </List>
      </If>
      <If when={stale() || failed()}>
        <Text role="alert" testID={stale() ? "batch-stale" : "batch-error"} class="shrink-0 bg-destructive/10 px-[18px] py-2 text-xs text-destructive">
          {t(stale() ? "modelBatch.stale" : "modelBatch.failed")}
        </Text>
      </If>
      <View class="shrink-0 flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <Text testID="batch-count" accessibilityLiveRegion="polite" class="min-w-0 flex-1 text-xs tabular-nums text-muted-foreground">{t("channels.selected", { count: String(selected().size) })}</Text>
        <Button testID="batch-cancel" onPress={props.close} disabled={saving()} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="batch-save" onPress={save} disabled={!canSave()}
          class="h-8 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t(enabled() ? "modelBatch.disable" : "modelBatch.enable")}</Text>
        </Button>
      </View>
    </Dialog>
  );
}
