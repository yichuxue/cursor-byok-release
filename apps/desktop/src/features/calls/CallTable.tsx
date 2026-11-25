import type { LlmCall } from "../../shared/api";
import { formatCompactInteger } from "../../shared/utils/numberFormat";
import controls from "../../shared/ui/Controls.module.scss";
import { DataTable, type DataTableColumn } from "../../shared/ui/DataTable";
import { Icon } from "../../shared/ui/Icon";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { externalLinkIcon } from "../../shared/ui/icons";
import styles from "./CallTable.module.scss";

export type CallTableDensity = "compact" | "full";

const value = (input: string | number | null) => input ?? "-";
const milliseconds = (input: number | null) => input == null ? "-" : `${input} ms`;

function formatShortTime(timestampMs: number) {
  const date = new Date(timestampMs);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function formatDuration(input: number | null) {
  if (input == null) return "-";
  if (input >= 1000) return `${(input / 1000).toFixed(2)}s`;
  return `${input}ms`;
}

function statusTone(status: string) {
  if (status === "completed" || status === "succeeded") return "completed";
  if (status === "failed" || status === "error") return "failed";
  return "running";
}

function statusText(status: string) {
  if (status === "completed" || status === "succeeded") return t("成功");
  if (status === "failed" || status === "error") return t("失败");
  if (status === "running" || status === "pending") return t("进行中");
  return status;
}

export function CallTable({
  calls,
  density = "compact",
  selectedCallId,
  onSelect,
  onOpenExternal,
}: {
  calls: LlmCall[];
  density?: CallTableDensity;
  selectedCallId?: string | null;
  onSelect: (call: LlmCall) => void;
  onOpenExternal: (call: LlmCall) => void;
}) {
  const statusColumn: DataTableColumn<LlmCall> = {
    key: "status",
    header: t("状态"),
    render: (call) => {
      const tone = statusTone(call.status);
      return (
        <span className={[styles.status, styles[tone]].filter(Boolean).join(" ")}>
          <i className={styles.statusDot} aria-hidden="true" />
          {statusText(call.status)}
        </span>
      );
    },
  };

  const actionColumn: DataTableColumn<LlmCall> = {
    key: "actions",
    header: t("操作"),
    sticky: "right",
    render: (call) => (
      <TooltipTrigger label={t("在浏览器中打开")}>
        <button
          type="button"
          className={controls.iconButton}
          aria-label={t("在浏览器中打开")}
          onClick={(event) => {
            event.stopPropagation();
            onOpenExternal(call);
          }}
        >
          <Icon icon={externalLinkIcon} size="1.05em" />
        </button>
      </TooltipTrigger>
    ),
  };

  const compactColumns: DataTableColumn<LlmCall>[] = [
    {
      key: "created_at",
      header: t("时间"),
      className: styles.monoCell,
      render: (call) => formatShortTime(call.created_at_ms),
      title: (call) => new Date(call.created_at_ms).toLocaleString(),
    },
    {
      key: "display_name",
      header: t("模型"),
      render: (call) => (
        <div className={styles.modelCell}>
          <span className={styles.modelPrimary}>{call.display_name || call.model_id}</span>
          {call.display_name && call.display_name !== call.model_id && (
            <span className={styles.modelSecondary}>{call.model_id}</span>
          )}
        </div>
      ),
      title: (call) => `${call.display_name} (${call.model_id})`,
    },
    statusColumn,
    {
      key: "route",
      header: t("路由"),
      render: (call) => (
        <span className={styles.routePill}>
          {call.route === "cursor_official" ? t("Cursor 官方") : "BYOK"}
        </span>
      ),
    },
    {
      key: "duration",
      header: t("耗时"),
      className: styles.monoCell,
      render: (call) => formatDuration(call.duration_ms),
    },
    {
      key: "total_tokens",
      header: "Tokens",
      className: styles.monoCell,
      render: (call) => call.total_tokens == null ? "-" : formatCompactInteger(call.total_tokens),
      title: (call) => call.total_tokens == null ? undefined : String(call.total_tokens),
    },
    actionColumn,
  ];

  const fullColumns: DataTableColumn<LlmCall>[] = [
    statusColumn,
    {
      key: "display_name",
      header: t("显示名称"),
      render: (call) => call.display_name,
      title: (call) => call.display_name,
    },
    {
      key: "created_at",
      header: t("时间"),
      className: styles.monoCell,
      render: (call) => new Date(call.created_at_ms).toLocaleString(),
    },
    {
      key: "model_id",
      header: t("模型名称"),
      render: (call) => call.model_id,
      title: (call) => call.model_id,
    },
    {
      key: "reasoning_effort",
      header: t("思考强度"),
      render: (call) => value(call.reasoning_effort),
    },
    {
      key: "fast",
      header: "Fast",
      render: (call) => call.fast == null ? "-" : call.fast ? t("是") : t("否"),
    },
    {
      key: "call_kind",
      header: t("调用类型"),
      render: (call) => call.call_kind === "cursor_official" ? t("Cursor 官方") : "LLM",
    },
    {
      key: "route",
      header: t("路由"),
      render: (call) => call.route === "cursor_official" ? t("Cursor 官方") : "BYOK",
    },
    {
      key: "finish_reason",
      header: "Finish Reason",
      render: (call) => value(call.finish_reason),
    },
    { key: "http", header: "HTTP", className: styles.monoCell, render: (call) => value(call.http_status) },
    { key: "duration", header: t("耗时"), className: styles.monoCell, render: (call) => milliseconds(call.duration_ms) },
    { key: "ttfb", header: "TTFB", className: styles.monoCell, render: (call) => milliseconds(call.ttfb_ms) },
    { key: "ttfr", header: "TTFR", className: styles.monoCell, render: (call) => milliseconds(call.ttfr_ms) },
    { key: "ttft", header: "TTFT", className: styles.monoCell, render: (call) => milliseconds(call.ttft_ms) },
    { key: "input_tokens", header: "Input Token", className: styles.monoCell, render: (call) => value(call.input_tokens) },
    { key: "output_tokens", header: "Output Token", className: styles.monoCell, render: (call) => value(call.output_tokens) },
    { key: "total_tokens", header: "Total Token", className: styles.monoCell, render: (call) => value(call.total_tokens) },
    { key: "cache_read", header: "Cache Read", className: styles.monoCell, render: (call) => value(call.cache_read_tokens) },
    { key: "cache_write", header: "Cache Write", className: styles.monoCell, render: (call) => value(call.cache_write_tokens) },
    { key: "reasoning_tokens", header: "Reasoning Token", className: styles.monoCell, render: (call) => value(call.reasoning_tokens) },
    { key: "message_count", header: t("消息数"), className: styles.monoCell, render: (call) => call.message_count },
    { key: "tool_count", header: t("工具数"), className: styles.monoCell, render: (call) => call.tool_count },
    { key: "detailed", header: t("详细记录"), render: (call) => (call.detailed ? t("是") : t("否")) },
    { key: "error_kind", header: "Error Kind", render: (call) => value(call.error_kind), title: (call) => call.error_kind ?? undefined },
    { key: "error_message", header: "Error Message", render: (call) => value(call.error_message), title: (call) => call.error_message ?? undefined },
    { key: "call_id", header: "Call ID", className: styles.monoCell, render: (call) => call.call_id, title: (call) => call.call_id },
    { key: "run_id", header: "Run ID", className: styles.monoCell, render: (call) => call.run_id, title: (call) => call.run_id },
    { key: "conversation_id", header: "Conversation ID", className: styles.monoCell, render: (call) => call.conversation_id, title: (call) => call.conversation_id },
    { key: "call_index", header: "Call Index", className: styles.monoCell, render: (call) => call.provider_call_index },
    actionColumn,
  ];

  return (
    <DataTable
      rows={calls}
      columns={density === "compact" ? compactColumns : fullColumns}
      rowKey={(call) => call.call_id}
      minWidth={density === "compact" ? 560 : 3860}
      selectedRowKey={selectedCallId}
      onRowClick={onSelect}
    />
  );
}
