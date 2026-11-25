import type { EChartsCoreOption } from "echarts/core";
import { useMemo, useState } from "react";
import type { TokenUsageGranularity } from "../../../shared/api";
import { useAppStore } from "../../../shared/store/appStore";
import { formatCompactInteger } from "../../../shared/utils/numberFormat";
import { EChart } from "./EChart";
import styles from "./DailyTokenUsageChart.module.scss";

export type DailyTokenUsage = {
  bucketStartMs: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
};

type TooltipItem = {
  dataIndex: number;
};

function colorMark(color: string): string {
  return `<span style="display:inline-block;width:8px;height:8px;margin-right:6px;border-radius:50%;background-color:${color};vertical-align:middle"></span>`;
}

function formatDay(value: Date) {
  return `${value.getUTCMonth() + 1}/${value.getUTCDate()}`;
}

function pad(value: number) {
  return String(value).padStart(2, "0");
}

function formatAxisLabel(bucketStartMs: number, granularity: TokenUsageGranularity) {
  const value = new Date(bucketStartMs);
  if (granularity === "minute") return `${pad(value.getHours())}:${pad(value.getMinutes())}`;
  if (granularity === "hour") return `${pad(value.getHours())}:00`;
  const day = value.getUTCDay();
  if (day === 6) return t("周六");
  if (day === 0) return t("周日");
  return formatDay(value);
}

function formatTooltipTime(bucketStartMs: number, granularity: TokenUsageGranularity) {
  const value = new Date(bucketStartMs);
  if (granularity === "day") return formatDay(value);
  const time = `${pad(value.getHours())}:${pad(value.getMinutes())}`;
  return `${value.getMonth() + 1}/${value.getDate()} ${time}`;
}

function totalTokens(day: DailyTokenUsage) {
  return day.inputTokens + day.cacheReadTokens + day.cacheWriteTokens + day.outputTokens;
}

export function DailyTokenUsageChart({
  data,
  granularity,
}: {
  data: DailyTokenUsage[];
  granularity: TokenUsageGranularity;
}) {
  const { theme } = useAppStore();
  const [hovered, setHovered] = useState(false);
  const isLight = theme === "default-light";

  const palette = useMemo(() => (isLight ? {
    total: "#52525b",
    totalFillTop: "rgba(82, 82, 91, 0.16)",
    totalFillBottom: "rgba(82, 82, 91, 0.01)",
    cacheRead: "#059669",
    cacheFillTop: "rgba(5, 150, 105, 0.2)",
    cacheFillBottom: "rgba(5, 150, 105, 0.01)",
    input: "#52525b",
    cacheWrite: "#7c3aed",
    output: "#d97706",
    grid: "rgba(24, 24, 27, 0.06)",
    axisLine: "rgba(24, 24, 27, 0.12)",
    axisText: "#71717a",
    levelLine: "#d97706",
    tooltipBg: "#ffffff",
    tooltipBorder: "#d4d4d8",
    tooltipText: "#18181b",
  } : {
    total: "#cbd5e1",
    totalFillTop: "rgba(203, 213, 225, 0.18)",
    totalFillBottom: "rgba(203, 213, 225, 0.01)",
    cacheRead: "#34d399",
    cacheFillTop: "rgba(52, 211, 153, 0.24)",
    cacheFillBottom: "rgba(52, 211, 153, 0.01)",
    input: "#cbd5e1",
    cacheWrite: "#a78bfa",
    output: "#f59e0b",
    grid: "rgba(244, 244, 245, 0.08)",
    axisLine: "rgba(244, 244, 245, 0.16)",
    axisText: "#8e939e",
    levelLine: "#f59e0b",
    tooltipBg: "#191b20",
    tooltipBorder: "#2c3038",
    tooltipText: "#f4f4f5",
  }), [isLight]);

  const totals = useMemo(() => data.map(totalTokens), [data]);
  const nonZeroTotals = useMemo(() => totals.filter((total) => total !== 0), [totals]);
  const averageLevel = nonZeroTotals.length === 0
    ? 0
    : nonZeroTotals.reduce((sum, total) => sum + total, 0) / nonZeroTotals.length;

  const option = useMemo<EChartsCoreOption>(() => ({
    animationDuration: 420,
    animationEasing: "cubicOut",
    grid: { top: 10, right: 14, bottom: 22, left: 14, containLabel: false },
    tooltip: {
      trigger: "axis",
      confine: true,
      backgroundColor: palette.tooltipBg,
      borderColor: palette.tooltipBorder,
      borderWidth: 1,
      textStyle: { color: palette.tooltipText, fontFamily: '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei UI", sans-serif' },
      extraCssText: "border-radius: 10px; box-shadow: var(--oa-tooltip-shadow); font-size: var(--daily-token-tooltip-font-size); line-height: 1.6; padding: 10px 12px;",
      axisPointer: {
        type: "line",
        lineStyle: { color: palette.total, width: 1, type: "dashed" },
      },
      formatter: (params: unknown) => {
        const first = (params as TooltipItem[])[0];
        if (!first) return "";
        const day = data[first.dataIndex];
        if (!day) return "";
        return [
          `<strong>${formatTooltipTime(day.bucketStartMs, granularity)}</strong>`,
          `${t("总请求")}：${formatCompactInteger(totalTokens(day))}`,
          `${colorMark(palette.input)}${t("输入（非缓存）")}：${formatCompactInteger(day.inputTokens)}`,
          `${colorMark(palette.cacheRead)}${t("缓存输入")}：${formatCompactInteger(day.cacheReadTokens)}`,
          `${colorMark(palette.cacheWrite)}${t("缓存写入")}：${formatCompactInteger(day.cacheWriteTokens)}`,
          `${colorMark(palette.output)}${t("模型输出")}：${formatCompactInteger(day.outputTokens)}`,
        ].join("<br/>");
      },
    },
    xAxis: {
      type: "category",
      boundaryGap: false,
      data: data.map(({ bucketStartMs }) => bucketStartMs),
      axisTick: { show: false },
      axisLine: { lineStyle: { color: palette.axisLine } },
      axisLabel: {
        interval: "auto",
        hideOverlap: true,
        formatter: (_value: string, index: number) => data[index] ? formatAxisLabel(data[index].bucketStartMs, granularity) : "",
        color: palette.axisText,
        fontFamily: "HFKos",
        margin: 10,
      },
    },
    yAxis: {
      type: "value",
      min: 0,
      splitNumber: 3,
      axisLabel: { show: false },
      axisLine: { show: false },
      axisTick: { show: false },
      splitLine: { lineStyle: { color: palette.grid, type: "dashed" } },
    },
    series: [
      {
        name: t("总请求"),
        type: "line",
        smooth: 0.36,
        showSymbol: data.length <= 2,
        symbol: "circle",
        symbolSize: 6,
        data: totals,
        lineStyle: { width: 2.2, color: palette.total },
        itemStyle: { color: palette.total },
        areaStyle: {
          color: {
            type: "linear",
            x: 0,
            y: 0,
            x2: 0,
            y2: 1,
            colorStops: [
              { offset: 0, color: palette.totalFillTop },
              { offset: 1, color: palette.totalFillBottom },
            ],
          },
        },
        markLine: averageLevel > 0 ? {
          silent: true,
          symbol: "none",
          lineStyle: { color: palette.levelLine, opacity: hovered ? 0.9 : 0, type: "dashed", width: 1.5 },
          label: {
            show: hovered,
            position: "insideStartTop",
            formatter: t("平均"),
            color: palette.levelLine,
            distance: 6,
          },
          data: [{ yAxis: averageLevel }],
        } : undefined,
      },
      {
        name: t("缓存输入"),
        type: "line",
        smooth: 0.36,
        showSymbol: data.length <= 2,
        symbol: "circle",
        symbolSize: 5,
        data: data.map(({ cacheReadTokens }) => cacheReadTokens),
        lineStyle: { width: 1.8, color: palette.cacheRead },
        itemStyle: { color: palette.cacheRead },
        areaStyle: {
          color: {
            type: "linear",
            x: 0,
            y: 0,
            x2: 0,
            y2: 1,
            colorStops: [
              { offset: 0, color: palette.cacheFillTop },
              { offset: 1, color: palette.cacheFillBottom },
            ],
          },
        },
      },
    ],
  }), [averageLevel, data, granularity, hovered, palette, totals]);

  return <EChart
    option={option}
    className={styles.root}
    onMouseEnter={() => setHovered(true)}
    onMouseLeave={() => setHovered(false)}
  />;
}
