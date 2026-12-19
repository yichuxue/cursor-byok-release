import type { ChannelRow, ModelRow } from "cursor-byok/native";
import { cleanup, computed, Image, List, signal, Text, token, View, type ListRef } from "nsh";
import { Button, Dialog, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import downIcon from "../../assets/mdi/chevron-down.svg";

const rowHeight = 52;

export function ModelOrder(props: {
  models: ModelRow[];
  channels: ChannelRow[];
  blocked: boolean;
  save: (previous: string[], ordered: string[], dialogOpen: () => boolean) => Promise<boolean>;
  close: () => void;
}) {
  const previous = props.models.map(row => row.id);
  const draft = signal(props.models);
  const channels = new Map(props.channels.map(channel => [channel.id, channel]));
  const saving = signal(false);
  const failed = signal(false);
  const changed = computed(() => draft().some((row, index) => row.id !== previous[index]));
  const stale = computed(() => props.models.length !== previous.length || props.models.some((row, index) => row.id !== previous[index]));
  const canSave = () => changed() && !stale() && !saving() && !props.blocked;
  let list: ListRef;
  let active = true;
  cleanup(() => { active = false; });

  function move(from: number, to: number) {
    if (saving() || stale() || to < 0 || to >= draft().length) return;
    const next = [...draft()];
    [next[from], next[to]] = [next[to], next[from]];
    failed.set(false);
    draft.set(next);
    list.scrollToIndex({ index: to, viewPosition: 0.5, animated: false });
  }

  async function save() {
    if (!active || !canSave()) return;
    saving.set(true);
    failed.set(false);
    const saved = await props.save(previous, draft().map(row => row.id), () => active);
    if (!active) return;
    if (saved) props.close();
    else {
      failed.set(true);
      saving.set(false);
    }
  }

  return (
    <Dialog accessibilityLabel={t("modelOrder.title")} animation="fade" backdropTestID="order-backdrop" backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()} closeOnEscape={!saving()} onOpenChange={props.close}
      class="m-auto w-[90%] max-w-[620px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="gap-1 border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("modelOrder.title")}</Text>
        <Text class="text-xs text-muted-foreground">{t("modelOrder.hint")}</Text>
      </View>
      <List testID="order-list" ref={ref => { list = ref; }} each={draft()} keyExtractor={row => row.id} estimatedItemSize={rowHeight}
        style={{ height: Math.min(6, previous.length) * rowHeight }}>
        {(row, index) => {
          const channel = () => channels.get(row().channelId);
          const source = () => channel()?.name ?? t("channels.unassigned");
          const subtitle = () => [source(), URL.parse(channel()?.baseUrl ?? "")?.host, row().model !== row().name ? row().model : ""].filter(Boolean).join(" · ");
          const name = () => `${row().name} · ${subtitle()}`;
          return (
            <View class="flex-row items-center gap-2 border-b border-border px-4 hover:bg-muted/50" style={{ height: rowHeight }}>
              <Text testID={`order-position-${row().id}`} accessibilityLabel={String(index() + 1)}
                class="w-8 shrink-0 text-xs tabular-nums text-muted-foreground">{index() + 1}</Text>
              <View class="min-w-0 flex-1 gap-0.5" tooltip={
                <Tooltip class="max-w-[420px] rounded-md border border-border bg-card px-2.5 py-2 shadow-sm">
                  <Text class="text-xs text-foreground">{name()}</Text>
                </Tooltip>
              }>
                <Text class="truncate text-[13px] font-medium text-foreground">{row().name}</Text>
                <Text class="truncate text-xs text-muted-foreground">{subtitle()}</Text>
              </View>
              <If when={row().isDefault}><Text class="shrink-0 text-xs font-medium text-primary">{t("models.defaultModel")}</Text></If>
              <Each of={[-1, 1]}>{offset => {
                const up = () => offset() < 0;
                const target = () => index() + offset();
                return (
                  <Button testID={`order-${up() ? "up" : "down"}-${row().id}`}
                    accessibilityLabel={t(up() ? "modelOrder.up" : "modelOrder.down", { name: name() })}
                    disabled={saving() || stale() || target() < 0 || target() >= previous.length}
                    onPress={() => move(index(), target())}
                    class="size-7 shrink-0 items-center justify-center rounded-md border border-border hover:bg-muted disabled:opacity-40 focus-visible:ring-2 focus-visible:ring-primary">
                    <Image src={downIcon} class="size-4" style={{ tintColor: token("foreground"), transform: [{ rotate: up() ? "180deg" : "0deg" }] }} />
                  </Button>
                );
              }}</Each>
            </View>
          );
        }}
      </List>
      <If when={stale() || failed()}>
        <Text testID={stale() ? "order-stale" : "order-error"} role="alert" class="bg-destructive/10 px-[18px] py-2 text-xs text-destructive">
          {t(stale() ? "modelOrder.stale" : "modelOrder.failed")}
        </Text>
      </If>
      <View class="flex-row items-center justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button testID="order-cancel" onPress={props.close} disabled={saving()}
          class="h-8 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="order-save" onPress={save} disabled={!canSave()}
          class="h-8 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("modelOrder.save")}</Text>
        </Button>
      </View>
    </Dialog>
  );
}
