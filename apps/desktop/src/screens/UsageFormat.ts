import type { Usage, UsageDay } from "../shell/GatewayTypes";
import { t } from "nsh/i18n";

const units = [
  [1e12, "T"], [1e9, "B"], [1e6, "M"], [1e3, "K"],
] as const;

export function compact(value: number) {
  const index = units.findIndex(([threshold]) => value >= threshold);
  if (index < 0) return String(value);
  const [threshold, suffix] = units[index];
  const scaled = value / threshold;
  const rounded = scaled.toFixed(scaled < 100 ? 1 : 0).replace(/\.0$/, "");
  if (rounded === "1000" && index > 0) return `1${units[index - 1][1]}`;
  return `${rounded}${suffix}`;
}

export function estimatedCost(value: number, unknown: number, calls: number) {
  if (unknown > 0 && unknown === calls) return "—";
  const amount = value > 0 && value < 0.01 ? "<$0.01" : `$${value.toFixed(2)}`;
  return unknown ? `${amount}*` : amount;
}

export function callCost(value: number) {
  if (value < 0) return "—";
  if (value > 0 && value < 0.000001) return "<$0.000001";
  return `$${value.toFixed(6).replace(/(\.\d{2,}?)0+$/, "$1")}`;
}

export function totalUsage(usage: Pick<UsageDay, "totalTokens" | "unknownTotalCalls" | "measuredCalls">, format = compact) {
  if (!usage.unknownTotalCalls) return format(usage.totalTokens);
  return usage.measuredCalls ? `${format(usage.totalTokens)}*` : "—";
}

export function tokenCount(value: string) {
  if (value === "—") return value;
  return value === "1" || value === "1*" ? t("usage.oneToken", { value }) : t("usage.manyTokens", { value });
}

export function subtotal(value: number, known: number, calls: number, format = compact) {
  if (known === calls) return format(value);
  return known ? `${format(value)}*` : "—";
}

export function promptUsage(usage: Usage) {
  const prompt = usage.inputTokens + usage.cachedTokens + usage.cacheWriteTokens;
  if (usage.inputCalls === usage.requests) return compact(prompt);
  return usage.inputCalls || usage.cacheReadCalls || usage.cacheWriteCalls ? `${compact(prompt)}*` : "—";
}

export function rate(part: number, total: number) {
  return total > 0 ? `${(part / total * 100).toFixed(1)}%` : "--";
}

