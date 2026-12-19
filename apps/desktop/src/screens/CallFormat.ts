import type { CallRow } from "cursor-byok/native";
import { locale } from "nsh";
import { t } from "nsh/i18n";

export function trimCallSearch(value: string) {
  const whitespace = /[\s\u0085]/u;
  let start = 0;
  let end = value.length;
  while (start < end && whitespace.test(value[start])) start++;
  while (end > start && whitespace.test(value[end - 1])) end--;
  return value.slice(start, end);
}

export function sendPhase(row: Pick<CallRow, "status" | "sendState"> & { route?: string }) {
  switch (row.sendState) {
    case "failed_before_send":
      if (row.route === "cursor_official") return "unknown";
      return row.status === "cancelled" ? "cancelled_before_send" : "failed_before_send";
    case "send_started":
    case "response_received": return row.sendState;
    default: return "unknown";
  }
}

export function retryAdvice(call: Pick<CallRow, "route" | "status" | "sendState">) {
  if (call.status === "running") return t("log.retryRunning");
  if (call.status === "completed") return;
  switch (sendPhase(call)) {
    case "cancelled_before_send": return t("log.retryAfterCancellation");
    case "failed_before_send": return t("log.retryBeforeSend");
    default: return t("log.retryCheckProvider");
  }
}

export function statusLabel(status: string, context: "single" | "group" = "single") {
  switch (status) {
    case "all": return t("log.all");
    case "running": return t("log.running");
    case "completed": return t(context === "group" ? "log.completed" : "log.singleCompleted");
    case "error": return t("log.error");
    case "cancelled": return t(context === "group" ? "log.cancelled" : "log.singleCancelled");
    case "interrupted": return t(context === "group" ? "log.interrupted" : "log.singleInterrupted");
    default: return status || "—";
  }
}

let countFormat: { language: string; numbers: Intl.NumberFormat } | undefined;

export function count(value: number) {
  if (value < 0) return "—";
  const language = locale();
  if (countFormat?.language !== language) countFormat = { language, numbers: new Intl.NumberFormat(language) };
  return countFormat.numbers.format(value);
}

export function elapsed(ms: number) {
  if (ms < 0) return "—";
  if (ms < 1000) return `${ms} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}

export function time(ms: number | null | undefined, precision: "seconds" | "milliseconds" = "seconds") {
  if (ms == null || !Number.isSafeInteger(ms) || ms < 0) return "—";
  const date = new Date(ms);
  if (!Number.isFinite(date.getTime())) return "—";
  const pad = (value: number) => String(value).padStart(2, "0");
  const short = `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  if (precision === "seconds") return short;
  return `${date.getFullYear()}-${short}.${String(date.getMilliseconds()).padStart(3, "0")}`;
}
