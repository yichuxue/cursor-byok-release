import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { api, type CallDetail, type LlmCall } from "../../shared/api";
import { formatCompactInteger } from "../../shared/utils/numberFormat";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { Select } from "../../shared/ui/Select";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { closeIcon, columnsIcon, externalLinkIcon, searchIcon } from "../../shared/ui/icons";
import { ScrollableContent } from "../../shared/virtual/ScrollableContent";
import { CallDetails } from "./CallDetails";
import { CallTable, type CallTableDensity } from "./CallTable";
import styles from "./CallsPage.module.scss";

const CALL_REFRESH_INTERVAL_MS = 2_000;

type StatusFilter = "all" | "completed" | "failed" | "running";

function matchesStatus(call: LlmCall, filter: StatusFilter) {
  if (filter === "all") return true;
  if (filter === "completed") return call.status === "completed" || call.status === "succeeded";
  if (filter === "failed") return call.status === "failed" || call.status === "error";
  return call.status !== "completed" && call.status !== "succeeded" && call.status !== "failed" && call.status !== "error";
}

function formatDuration(durationMs: number | null) {
  if (durationMs == null) return "-";
  if (durationMs >= 1000) return `${(durationMs / 1000).toFixed(2)}s`;
  return `${durationMs}ms`;
}

export function CallsPage() {
  const { calls } = useAppStore();
  const [searchParams, setSearchParams] = useSearchParams();
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("all");
  const [modelFilter, setModelFilter] = useState<string>("all");
  const [query, setQuery] = useState("");
  const [density, setDensity] = useState<CallTableDensity>("compact");
  const [selectedCallId, setSelectedCallId] = useState<string | null>(() => searchParams.get("call"));
  const [detail, setDetail] = useState<CallDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);

  useEffect(() => {
    const paramCall = searchParams.get("call");
    if (paramCall) {
      setSelectedCallId(paramCall);
      setSearchParams((prev) => {
        const next = new URLSearchParams(prev);
        next.delete("call");
        return next;
      }, { replace: true });
    }
  }, [searchParams, setSearchParams]);

  useEffect(() => {
    let disposed = false;
    const refreshCalls = () => {
      if (!disposed && document.visibilityState === "visible") {
        void appStore.refreshCalls();
      }
    };

    refreshCalls();
    const interval = window.setInterval(refreshCalls, CALL_REFRESH_INTERVAL_MS);
    window.addEventListener("focus", refreshCalls);
    document.addEventListener("visibilitychange", refreshCalls);
    return () => {
      disposed = true;
      window.clearInterval(interval);
      window.removeEventListener("focus", refreshCalls);
      document.removeEventListener("visibilitychange", refreshCalls);
    };
  }, []);

  useEffect(() => {
    if (!selectedCallId) {
      setDetail(null);
      setDetailError(null);
      setDetailLoading(false);
      return;
    }
    let cancelled = false;
    setDetail(null);
    setDetailError(null);
    setDetailLoading(true);
    void api.call(selectedCallId).then((value) => {
      if (!cancelled) setDetail(value);
    }).catch((cause) => {
      if (!cancelled) setDetailError(cause instanceof Error ? cause.message : String(cause));
    }).finally(() => {
      if (!cancelled) setDetailLoading(false);
    });
    return () => { cancelled = true; };
  }, [selectedCallId]);

  useEffect(() => {
    if (!selectedCallId) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setSelectedCallId(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [selectedCallId]);

  const counts = useMemo(() => {
    let completed = 0;
    let failed = 0;
    let running = 0;
    for (const call of calls) {
      if (matchesStatus(call, "completed")) completed += 1;
      else if (matchesStatus(call, "failed")) failed += 1;
      else running += 1;
    }
    return { all: calls.length, completed, failed, running };
  }, [calls]);

  const modelOptions = useMemo(() => {
    const names = new Map<string, string>();
    for (const call of calls) {
      const key = call.display_name || call.model_id;
      if (key && !names.has(key)) names.set(key, key);
    }
    return [
      { value: "all", label: t("全部模型") },
      ...[...names.entries()].map(([value, label]) => ({ value, label })),
    ];
  }, [calls]);

  const filteredCalls = useMemo(() => {
    const normalizedQuery = query.trim().toLowerCase();
    return calls.filter((call) => {
      if (!matchesStatus(call, statusFilter)) return false;
      if (modelFilter !== "all" && (call.display_name || call.model_id) !== modelFilter) return false;
      if (!normalizedQuery) return true;
      return [
        call.display_name,
        call.model_id,
        call.call_id,
        call.error_message,
        call.provider_type,
      ].some((field) => field?.toLowerCase().includes(normalizedQuery));
    });
  }, [calls, modelFilter, query, statusFilter]);

  const selectedCallSummary = useMemo(
    () => (selectedCallId ? calls.find((call) => call.call_id === selectedCallId) ?? detail?.call ?? null : null),
    [calls, detail?.call, selectedCallId],
  );

  const statusTabs: Array<{ key: StatusFilter; label: string; count: number }> = [
    { key: "all", label: t("全部"), count: counts.all },
    { key: "completed", label: t("成功"), count: counts.completed },
    { key: "failed", label: t("失败"), count: counts.failed },
    ...(counts.running > 0 ? [{ key: "running" as const, label: t("进行中"), count: counts.running }] : []),
  ];

  const content = (
    <div className={styles.page}>
      <div className={styles.filterBar}>
        <div className={styles.statusSegments} role="group" aria-label={t("按状态筛选")}>
          {statusTabs.map((tab) => (
            <button
              key={tab.key}
              type="button"
              aria-pressed={statusFilter === tab.key}
              onClick={() => setStatusFilter(tab.key)}
            >
              <span>{tab.label}</span>
              <span className={styles.segmentCount}>{tab.count}</span>
            </button>
          ))}
        </div>

        <div className={styles.filterRight}>
          <div className={styles.modelSelectWrap}>
            <Select
              value={modelFilter}
              ariaLabel={t("按模型筛选")}
              options={modelOptions}
              onChange={setModelFilter}
            />
          </div>
          <TooltipTrigger label={density === "compact" ? t("展开完整列") : t("切换精简列")}>
            <button
              type="button"
              className={[controls.secondary, density === "full" ? styles.activeToggle : ""].filter(Boolean).join(" ")}
              aria-pressed={density === "full"}
              onClick={() => setDensity((current) => current === "compact" ? "full" : "compact")}
            >
              <Icon icon={columnsIcon} size="1.05em" />
              <span>{density === "compact" ? t("精简列") : t("完整列")}</span>
            </button>
          </TooltipTrigger>
        </div>
      </div>

      <div className={[styles.workspace, selectedCallId ? styles.workspaceSplit : ""].filter(Boolean).join(" ")}>
        <div className={styles.tablePane}>
          <CallTable
            calls={filteredCalls}
            density={density}
            selectedCallId={selectedCallId}
            onSelect={(call) => setSelectedCallId((current) => current === call.call_id ? null : call.call_id)}
            onOpenExternal={(call) => void appStore.openCallDetails(call.call_id)}
          />
        </div>

        {selectedCallId && (
          <>
            <div className={styles.drawerBackdrop} onClick={() => setSelectedCallId(null)} aria-hidden="true" />
            <Card as="aside" className={styles.inspector} aria-label={t("调用详情")}>
              <div className={styles.inspectorHeader}>
                <div className={styles.inspectorTitleGroup}>
                  <strong className={styles.inspectorTitle}>
                    {selectedCallSummary?.display_name || selectedCallSummary?.model_id || t("调用详情")}
                  </strong>
                  <span className={styles.inspectorSubtitle}>
                    <code>{selectedCallId}</code>
                    {selectedCallSummary && <> · {selectedCallSummary.provider_type}</>}
                  </span>
                </div>
                <div className={styles.inspectorActions}>
                  <button
                    type="button"
                    className={`${controls.secondary} ${controls.small}`}
                    onClick={() => void appStore.openCallDetails(selectedCallId)}
                  >
                    <Icon icon={externalLinkIcon} size="1em" />
                    <span>{t("浏览器打开")}</span>
                  </button>
                  <TooltipTrigger label={t("关闭")}>
                    <button
                      type="button"
                      className={controls.iconButton}
                      aria-label={t("关闭")}
                      onClick={() => setSelectedCallId(null)}
                    >
                      <Icon icon={closeIcon} size="1.05em" />
                    </button>
                  </TooltipTrigger>
                </div>
              </div>

              {selectedCallSummary && (
                <div className={styles.inspectorMetrics}>
                  <div className={styles.inspectorMetric}>
                    <span>{t("耗时 / TTFT")}</span>
                    <strong>
                      {formatDuration(selectedCallSummary.duration_ms)}
                      {selectedCallSummary.ttft_ms != null && ` / ${selectedCallSummary.ttft_ms}ms`}
                    </strong>
                  </div>
                  <div className={styles.inspectorMetric}>
                    <span>{t("缓存读取")}</span>
                    <strong className={styles.metricSuccess}>
                      {selectedCallSummary.cache_read_tokens != null ? formatCompactInteger(selectedCallSummary.cache_read_tokens) : "-"}
                    </strong>
                  </div>
                  <div className={styles.inspectorMetric}>
                    <span>{t("总 Token")}</span>
                    <strong>
                      {selectedCallSummary.total_tokens != null ? formatCompactInteger(selectedCallSummary.total_tokens) : "-"}
                    </strong>
                  </div>
                </div>
              )}

              <div className={styles.inspectorBody}>
                <ScrollableContent className={styles.inspectorScroller} contentClassName={styles.inspectorContent}>
                  {detailError ? (
                    <div className={styles.inspectorMessage}>{detailError}</div>
                  ) : detailLoading || !detail ? (
                    <div className={styles.inspectorMessage}>{t("正在加载调用详情…")}</div>
                  ) : (
                    <CallDetails detail={detail} compact />
                  )}
                </ScrollableContent>
              </div>
            </Card>
          </>
        )}
      </div>
    </div>
  );

  return (
    <>
      <PageActions position="left">
        <label className={styles.searchField}>
          <Icon icon={searchIcon} size="1em" className={styles.searchIcon} />
          <input
            type="search"
            value={query}
            placeholder={t("搜索模型 / Call ID / 错误…")}
            aria-label={t("搜索调用记录")}
            onChange={(event) => setQuery(event.target.value)}
          />
        </label>
      </PageActions>
      <PageContent fixed title={t("调用明细")} contentClassName={styles.pageContent} sections={[{ key: "calls", estimatedHeight: 720, content }]} />
    </>
  );
}
