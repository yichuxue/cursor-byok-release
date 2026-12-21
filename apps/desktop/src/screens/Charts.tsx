import type { Usage } from "../shell/GatewayTypes";
import { computed, fontScale, locale, signal, Text, token, View } from "nsh";
import { Area, Cell, Dot, Grid, Plot, PlotAxis } from "nsh/base/plot";
import { t } from "nsh/i18n";
import { count } from "./CallFormat";
import { subtotal, tokenCount, totalUsage } from "./UsageFormat";

function trendRows(usage: Usage) {
  const daily = usage.granularity === "day";
  const dateLabel = new Intl.DateTimeFormat(locale(), { month: "2-digit", day: "2-digit", timeZone: daily ? "UTC" : undefined });
  return usage.series.map(bucket => {
    const date = new Date(bucket.startMs);
    const day = dateLabel.format(date);
    const clock = `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
    return {
      ...bucket,
      total: bucket.requests && !bucket.measuredCalls ? null : bucket.totalTokens,
      cacheRead: bucket.requests && !bucket.cacheReadCalls ? null : bucket.cachedTokens,
      tick: daily ? day : clock,
      time: daily ? day : `${day} ${clock}`,
    };
  });
}

type TrendRow = ReturnType<typeof trendRows>[number];

function TrendTooltip(props: { row: TrendRow }) {
  const details = () => [
    { label: t("usage.uncached"), color: token("chart-input"), value: props.row.inputTokens, known: props.row.inputCalls },
    { label: t("usage.cached"), color: token("chart-read"), value: props.row.cachedTokens, known: props.row.cacheReadCalls },
    { label: t("usage.cacheWrite"), color: token("chart-write"), value: props.row.cacheWriteTokens, known: props.row.cacheWriteCalls },
    { label: t("usage.output"), color: token("chart-output"), value: props.row.outputTokens, known: props.row.outputCalls },
  ];
  return (
    <View class="gap-0.5 rounded-lg border border-border bg-card px-2.5 py-1.5 shadow-sm">
      <Text class="text-xs font-semibold tabular-nums text-foreground">{props.row.time} · {t("usage.total")} {totalUsage(props.row)}</Text>
      <Each of={details()}>
        {item => (
          <View class="flex-row items-center gap-1.5">
            <View class="size-2 rounded-full" style={{ backgroundColor: item().color }} />
            <Text class="flex-1 text-xs text-muted-foreground">{item().label}</Text>
            <Text class="text-xs tabular-nums text-foreground">{subtotal(item().value, item().known, props.row.requests)}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

export function Trend(props: { usage: Usage }) {
  const rows = computed(() => trendRows(props.usage));
  const peak = computed(() => Math.max(0, ...rows().map(row => Math.max(row.total ?? 0, row.cacheRead ?? 0))));
  const width = signal(0);
  const tickCount = computed(() => {
    const samples = rows().length;
    if (samples < 3 || !width()) return Math.min(samples, 2);
    const intervals = samples - 1;
    const minSpacing = 72 * fontScale();
    const stride = Math.ceil(intervals * minSpacing / width());
    return 1 + Math.max(1, Math.floor(intervals / stride));
  });
  const tickLabel = computed(() => {
    const points = rows();
    return (index: number) => points[index]?.tick ?? "";
  });
  const hovered = signal<number | null>(null);
  const current = () => rows()[hovered() ?? -1];
  const accessible = () => {
    const row = current();
    return row ? `${row.time} · ${totalUsage(row, count)} · ${subtotal(row.cachedTokens, row.cacheReadCalls, row.requests, count)}` : "";
  };
  return (
    <View class="mx-3 min-h-[56px] flex-1 pb-[26px] pt-1.5" onLayout={({ bounds }) => width.set(bounds.size.width)}>
      <Plot
        testID="overview-trend"
        class="flex-1 focus-visible:ring-1 focus-visible:ring-primary"
        data={rows()}
        yScale={{ type: "linear", domain: [0, Math.max(10, peak())] }}
        accessibilityLabel={`${t("usage.total")} · ${t("usage.cached")}`}
        accessibilityValue={{ text: accessible() }}
        crossLineClass="w-px bg-muted-foreground/50"
        onHoverChange={({ index }) => hovered.set(index)}
        tooltipPlacement="pointer"
        tooltipOffset={8}
        tooltipContent={<If when={current()}>{row => <TrendTooltip row={row()} />}</If>}
      >
        <Grid ticks={4} class="stroke-border" style={{ strokeDasharray: "3 4" }} />
        <Area
          y1="total"
          curve="linear"
          class="stroke-chart-input"
          style={{ strokeWidth: 1.5 }}
          backgroundClass="bg-linear-to-b from-chart-input/15 to-chart-input/1"
          hoverDotClass="size-2 rounded-full border border-card bg-chart-input"
        />
        <Area
          y1="cacheRead"
          curve="linear"
          class="stroke-chart-read"
          style={{ strokeWidth: 1.5 }}
          backgroundClass="bg-linear-to-b from-chart-read/20 to-chart-read/1"
          hoverDotClass="size-2 rounded-full border border-card bg-chart-read"
        />
        <If when={rows().length === 1}>
          <Dot value="total" r={3} class="fill-chart-input" />
          <Dot value="cacheRead" r={3} class="fill-chart-read" />
        </If>
        <PlotAxis ticks={tickCount()} format={tickLabel()} labelClass="pt-1 text-xs tabular-nums text-muted-foreground" />
      </Plot>
      <If when={!props.usage.measuredCalls}>
        <View class="absolute inset-0 items-center justify-center" style={{ pointerEvents: "none" }}>
          <Text class="rounded-md bg-card px-2 text-xs text-muted-foreground">{props.usage.requests ? t("usage.unreported") : t("usage.noData")}</Text>
        </View>
      </If>
    </View>
  );
}

const levels = ["0", "1", "2", "3", "4"];
const weekdays = ["0", "1", "2", "3", "4", "5", "6"];

function calendarRows(days: Usage["calendar"]) {
  const month = new Intl.DateTimeFormat(locale(), { month: "short", timeZone: "UTC" });
  const peak = Math.max(1, ...days.map(day => day.totalTokens));
  const offset = days.length ? (new Date(days[0].startMs).getUTCDay() + 6) % 7 : 0;
  const months = new Map<number, string>();
  const cells = days.map((day, index) => {
    const date = new Date(day.startMs);
    const column = Math.floor((offset + index) / 7);
    if (date.getUTCDate() === 1) months.set(column, month.format(date));
    return {
      column: String(column),
      weekDay: String((offset + index) % 7),
      level: day.unknownTotalCalls && !day.measuredCalls ? "unknown" : String(Math.ceil(day.totalTokens / peak * 4)),
    };
  });
  return { cells, ticks: Array.from(months.keys()), monthLabel: (column: number) => months.get(column) ?? "" };
}

export function Heatmap(props: { usage: Usage }) {
  const calendar = computed(() => calendarRows(props.usage.calendar));
  const colors = computed(() => [token("heatmap-0"), token("heatmap-1"), token("heatmap-2"), token("heatmap-3"), token("heatmap-4")]);
  const hovered = signal<number | null>(null);
  const readout = () => {
    const day = props.usage.calendar[hovered() ?? -1];
    return day ? `${new Date(day.startMs).toISOString().slice(0, 10)} · ${tokenCount(totalUsage(day, count))}` : "";
  };
  return (
    <View class="h-[152px] shrink-0 gap-2 rounded-[14px] border border-border bg-card px-3.5 pb-8 pt-3">
      <View class="flex-row items-center justify-between">
        <Text role="header" class="text-[13px] font-semibold text-foreground">{t("usage.heatmap")}</Text>
        <View class="flex-row items-center gap-1">
          <If when={calendar().cells.some(day => day.level === "unknown")}>
            <View class="size-[9px] rounded-[2px] bg-muted-foreground" />
            <Text class="mr-2 text-xs text-muted-foreground">{t("usage.unreported")}</Text>
          </If>
          <Text class="text-xs text-muted-foreground">{t("usage.less")}</Text>
          <Each of={colors()}>{color => <View class="size-[9px] rounded-[2px]" style={{ backgroundColor: color() }} />}</Each>
          <Text class="text-xs text-muted-foreground">{t("usage.more")}</Text>
        </View>
      </View>
      <Plot
        testID="overview-heatmap"
        class="flex-1 focus-visible:ring-1 focus-visible:ring-primary"
        data={calendar().cells}
        xScale={{ type: "band", paddingInner: 0.1 }}
        yScale={{ type: "band", domain: weekdays, paddingInner: 0.17 }}
        colorScale={{ type: "ordinal", domain: levels, range: colors(), unknown: token("muted-foreground") }}
        accessibilityLabel={t("usage.heatmap")}
        accessibilityValue={{ text: readout() }}
        onHoverChange={({ index }) => hovered.set(index)}
        tooltipPlacement="pointer"
        tooltipOffset={8}
        tooltipContent={<Text class="rounded-md border border-border bg-card px-2 py-1 text-xs tabular-nums text-foreground">{readout()}</Text>}
      >
        <Cell x="column" y="weekDay" color="level" cornerRadii={2.5} hoverCellClass="rounded-[2px] outline-1 outline-foreground" />
        <PlotAxis tickValues={calendar().ticks} format={calendar().monthLabel} labelClass="pt-1 text-xs text-muted-foreground" />
      </Plot>
    </View>
  );
}
