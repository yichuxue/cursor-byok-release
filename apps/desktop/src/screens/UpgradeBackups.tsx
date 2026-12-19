import type { Gateway, UpgradeBackup } from "cursor-byok/native";
import { computed, locale, resource, signal, Text, View, type ViewRef } from "nsh";
import { Button, Pagination } from "nsh/base";
import { t } from "nsh/i18n";

const pageSize = 5;
const actionClass = "h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

function BackupTable(props: { rows: UpgradeBackup[] }) {
  const page = signal(1);
  const start = () => (page() - 1) * pageSize;
  const rows = computed(() => props.rows.slice(start(), start() + pageSize));
  const numbers = computed(() => new Intl.NumberFormat(locale()));
  return (
    <View class="gap-2">
      <View class="overflow-hidden rounded-lg border border-border">
        <View class="flex-row items-center gap-3 bg-muted/50 px-3 py-2">
          <Text class="min-w-0 flex-1 text-xs font-medium text-muted-foreground">{t("backups.time")}</Text>
          <Text class="min-w-0 flex-1 text-xs font-medium text-muted-foreground">{t("backups.version")}</Text>
          <Text class="w-[184px] text-end text-xs font-medium text-muted-foreground">{t("backups.size")}</Text>
        </View>
        <Each of={rows()}>{(row, index) => (
          <View testID={`backups-entry-${index()}`} class="flex-row items-center gap-3 border-t border-border px-3 py-1.5">
            <Text testID={`backups-time-${index()}`} class="min-w-0 flex-1 text-xs tabular-nums text-foreground">
              {new Date(row().createdAtMs).toISOString().replace("T", " ").replace("Z", "")}
            </Text>
            <Text testID={`backups-version-${index()}`} class="min-w-0 flex-1 text-xs tabular-nums text-foreground">{String(row().version)}</Text>
            <Text testID={`backups-bytes-${index()}`} class="w-[184px] text-end text-xs tabular-nums text-foreground">{numbers().format(row().bytes)}</Text>
          </View>
        )}</Each>
      </View>
      <If when={props.rows.length > pageSize}>
        <View class="flex-row flex-wrap items-center justify-between gap-2">
          <Text testID="backups-range" accessibilityLiveRegion="polite" class="text-xs tabular-nums text-muted-foreground">
            {t("log.range", { from: numbers().format(start() + 1), to: numbers().format(start() + rows().length), total: numbers().format(props.rows.length) })}
          </Text>
          <Pagination testID="backups-pagination" accessibilityLabel={t("backups.title")}
            previousAccessibilityLabel={t("log.previous")} nextAccessibilityLabel={t("log.next")}
            page={page()} totalPages={Math.ceil(props.rows.length / pageSize)} onChange={event => page.set(event.page)}
            class="flex-row items-center gap-0.5"
            itemClass="h-7 min-w-7 items-center justify-center rounded-[7px] px-1.5 text-xs text-foreground hover:bg-muted selected:bg-accent selected:hover:bg-accent disabled:opacity-40 focus-visible:ring-2 focus-visible:ring-primary" />
        </View>
      </If>
    </View>
  );
}

function BackupList(props: { query: Gateway["upgradeBackups"] }) {
  const result = resource(() => props.query());
  const failed = () => result.state() === "errored";
  const ready = () => result.state() === "ready" ? result() : undefined;
  const message = () => {
    if (!failed()) return t("backups.loading");
    const error = result.error();
    return t((error instanceof Error ? error.message : error) === "upgrade backup limit exceeded" ? "backups.limit" : "backups.failed");
  };
  const refreshLabel = () => t(failed() ? "nav.retry" : "nav.refresh");
  return (
    <View class="gap-2">
      <View class="flex-row items-center gap-4">
        <Text testID="backups-notice" class="min-w-0 flex-1 text-xs text-muted-foreground">{t("backups.notice")}</Text>
        <Button testID="backups-refresh" accessibilityLabel={refreshLabel()} disabled={result.loading()} onPress={result.refetch} class={actionClass}>
          <Text class="text-xs font-medium text-foreground">{refreshLabel()}</Text>
        </Button>
      </View>
      <If when={ready()} else={
        <Text testID="backups-status" role={failed() ? "alert" : "text"} accessibilityLiveRegion="polite"
          class={failed() ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{message()}</Text>
      }>
        {rows => (
          <If when={rows().length} else={
            <Text testID="backups-empty" accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("backups.empty")}</Text>
          }>
            <BackupTable rows={rows()} />
          </If>
        )}
      </If>
    </View>
  );
}

export function UpgradeBackups(props: { query: Gateway["upgradeBackups"] }) {
  const expanded = signal(false);
  const label = () => t(expanded() ? "backups.hide" : "backups.show");
  let panel: ViewRef;
  function toggle() {
    expanded.set(!expanded());
    if (expanded()) panel.reveal({ vertical: "start", animated: false });
  }
  return (
    <View testID="backups-panel" ref={ref => { panel = ref; }} class="gap-2 border-t border-border px-[18px] py-3">
      <View class="flex-row items-center justify-between gap-3">
        <Text role="header" class="min-w-0 flex-1 text-[13px] font-semibold text-foreground">{t("backups.title")}</Text>
        <Button testID={expanded() ? "backups-close" : "backups-open"} expanded={expanded()} accessibilityLabel={label()} onPress={toggle} class={actionClass}>
          <Text class="text-xs font-medium text-foreground">{label()}</Text>
        </Button>
      </View>
      <If when={expanded()}><BackupList query={props.query} /></If>
    </View>
  );
}
