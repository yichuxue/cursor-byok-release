import { Text, View } from "nsh";
import { Button } from "nsh/base";
import { t } from "nsh/i18n";

export type MetricKey = "tokens" | "cache_hit" | "cost";
export type MetricFilter = MetricKey | `${MetricKey}_missing`;

function metricKey(filter: MetricFilter): MetricKey {
  switch (filter) {
    case "tokens_missing": return "tokens";
    case "cache_hit_missing": return "cache_hit";
    case "cost_missing": return "cost";
    default: return filter;
  }
}

export function metricLabel(metric: MetricKey) {
  switch (metric) {
    case "tokens": return t("usage.tokens");
    case "cache_hit": return t("usage.hitRate");
    case "cost": return t("usage.cost");
  }
}

export function CallMetric(props: { filter: MetricFilter; select: (filter: MetricFilter | null) => void }) {
  const key = () => metricKey(props.filter);
  const included = () => props.filter === key();
  const summary = () => t(included() ? "log.metricIncluded" : "log.metricMissing", { metric: metricLabel(key()) });
  const toggle = () => t(included() ? "log.showMissing" : "log.showIncluded");
  return (
    <View class="shrink-0 flex-row items-center gap-2 rounded-[9px] bg-muted px-3 py-1">
      <Text testID="calls-metric" accessibilityLabel={summary()} class="min-w-0 flex-1 text-xs font-medium text-foreground">{summary()}</Text>
      <Button testID="calls-metric-toggle" accessibilityLabel={toggle()} accessibilityDescription={summary()}
        onPress={() => props.select(included() ? `${key()}_missing` : key())}
        class="h-6 shrink-0 justify-center rounded-md px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
        <Text class="text-xs font-medium text-primary">{toggle()}</Text>
      </Button>
      <Button testID="calls-metric-clear" accessibilityLabel={t("log.clearMetric")} onPress={() => props.select(null)}
        class="h-6 shrink-0 justify-center rounded-md px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
        <Text class="text-xs font-medium text-primary">{t("log.clearMetric")}</Text>
      </Button>
    </View>
  );
}
