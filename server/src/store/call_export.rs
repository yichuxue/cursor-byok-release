use serde::Serialize;
use sqlx::{Sqlite, Transaction};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use super::{
    call_attempts::ATTEMPTS_BY_CALL, call_page::page_queries, diagnostics::call_error_kinds,
    now_ms, CallFilter, Store,
};
use crate::{
    calls,
    model::{SelectionReason, SendState},
    Error, Result,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct CallExportLimits {
    pub calls: i64,
    pub attempts_per_call: i64,
    pub bytes: usize,
    pub record_bytes: usize,
}

impl Default for CallExportLimits {
    fn default() -> Self {
        Self {
            calls: 100_000,
            attempts_per_call: 100,
            bytes: 64 * 1024 * 1024,
            record_bytes: 256 * 1024,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CallExportSummary {
    pub total_calls: i64,
    pub exported_calls: i64,
    pub omitted_calls: i64,
    pub exported_attempts: i64,
    pub omitted_attempts_in_exported_calls: i64,
    pub truncated: bool,
    pub truncation_reasons: Vec<&'static str>,
    pub limits: CallExportLimits,
}

#[derive(Serialize)]
struct ExportCall {
    #[serde(flatten)]
    call: ExportCallSummary,
    metadata: Option<CallMetadata>,
    attempts: Vec<ExportAttempt>,
    total_attempts: i64,
    omitted_attempts: i64,
}

#[derive(Serialize, sqlx::FromRow)]
struct ExportCallSummary {
    call_id: String,
    model_id: String,
    response_model_id: Option<String>,
    destination: Option<String>,
    protocol: String,
    ttft_ms: Option<i64>,
    http_status: Option<i64>,
    status: String,
    send_state: SendState,
    created_at_ms: i64,
    duration_ms: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    estimated_cost_usd: Option<f64>,
    route: String,
    conversation_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ExportPageRow {
    #[sqlx(flatten)]
    call: ExportCallSummary,
    text_bytes: i64,
}

#[derive(Serialize, sqlx::FromRow)]
struct CallMetadata {
    run_id: String,
    provider_call_index: i64,
    model_hash: Option<String>,
    provider_type: String,
    display_name: String,
    selection_reason: Option<SelectionReason>,
    reasoning_effort: Option<String>,
    fast: Option<bool>,
    context_window_tokens: Option<i64>,
    finish_reason: Option<String>,
    error_kind: Option<String>,
    request_started_at_ms: Option<i64>,
    response_headers_at_ms: Option<i64>,
    first_event_at_ms: Option<i64>,
    first_text_at_ms: Option<i64>,
    first_valid_response_at_ms: Option<i64>,
    finished_at_ms: Option<i64>,
    queue_ms: Option<i64>,
    ttfb_ms: Option<i64>,
    ttfr_ms: Option<i64>,
    total_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    cache_write_tokens: Option<i64>,
    reasoning_tokens: Option<i64>,
    message_count: i64,
    tool_count: i64,
    request_bytes: Option<i64>,
    response_bytes: i64,
    stream_event_count: i64,
    input_per_million: Option<f64>,
    output_per_million: Option<f64>,
    cache_read_per_million: Option<f64>,
    cache_write_per_million: Option<f64>,
}

#[derive(Serialize, sqlx::FromRow)]
struct ExportAttempt {
    attempt_id: String,
    attempt_index: i64,
    channel_grant_id: Option<i64>,
    deployment_grant_id: Option<i64>,
    status: String,
    send_state: SendState,
    destination: Option<String>,
    protocol: String,
    model_id: String,
    response_model_id: Option<String>,
    max_output_tokens: Option<i64>,
    created_at_ms: i64,
    request_started_at_ms: Option<i64>,
    response_headers_at_ms: Option<i64>,
    first_event_at_ms: Option<i64>,
    first_text_at_ms: Option<i64>,
    finished_at_ms: Option<i64>,
    duration_ms: Option<i64>,
    ttfb_ms: Option<i64>,
    ttft_ms: Option<i64>,
    http_status: Option<i64>,
    finish_reason: Option<String>,
    error_kind: Option<String>,
    request_bytes: Option<i64>,
    response_bytes: i64,
    stream_event_count: i64,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    total_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    cache_write_tokens: Option<i64>,
    reasoning_tokens: Option<i64>,
    estimated_cost_usd: Option<f64>,
    input_per_million: Option<f64>,
    output_per_million: Option<f64>,
    cache_read_per_million: Option<f64>,
    cache_write_per_million: Option<f64>,
}

const METADATA: &str = "SELECT run_id, provider_call_index, model_hash, provider_type,
    display_name, selection_reason, reasoning_effort, fast,
    CASE WHEN typeof(context_window_tokens) = 'integer' AND context_window_tokens BETWEEN 1 AND 2147483647
         THEN context_window_tokens END AS context_window_tokens,
    finish_reason, error_kind, request_started_at_ms,
    response_headers_at_ms, first_event_at_ms, first_text_at_ms, first_valid_response_at_ms,
    finished_at_ms, queue_ms, ttfb_ms, ttfr_ms, total_tokens, cache_read_tokens,
    cache_write_tokens, reasoning_tokens, message_count, tool_count, request_bytes,
    response_bytes, stream_event_count, input_per_million, output_per_million,
    cache_read_per_million, cache_write_per_million FROM llm_calls WHERE call_id = ?";

fn text_bytes(fields: &[&str]) -> String {
    fields
        .iter()
        .map(|field| format!("COALESCE(length(CAST({field} AS BLOB)), 0)"))
        .collect::<Vec<_>>()
        .join(" + ")
}

fn export_page(calls_sql: &str) -> String {
    let text_fields = [
        "call_id",
        "model_id",
        "response_model_id",
        "destination",
        "protocol",
        "status",
        "send_state",
        "route",
        "conversation_id",
    ];
    let fields = text_fields
        .iter()
        .map(|field| {
            let value = if *field == "conversation_id" {
                "NULLIF(conversation_id, '')"
            } else {
                field
            };
            let fallback = match *field {
                "response_model_id" | "destination" | "conversation_id" => "NULL",
                "send_state" => "'unknown'",
                _ => "''",
            };
            format!("CASE WHEN text_bytes <= ?10 THEN {value} ELSE {fallback} END AS {field}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT {fields}, text_bytes, ttft_ms, http_status, created_at_ms, duration_ms,
                input_tokens, output_tokens, estimated_cost_usd
         FROM (SELECT history.*, {bytes} AS text_bytes FROM ({calls_sql}) AS history) AS bounded
         ORDER BY bounded.created_at_ms DESC, bounded.call_id DESC, bounded.route ASC",
        bytes = text_bytes(&text_fields),
    )
}

fn related_text_bytes() -> String {
    let metadata = text_bytes(&[
        "run_id",
        "model_hash",
        "provider_type",
        "display_name",
        "selection_reason",
        "reasoning_effort",
        "finish_reason",
        "error_kind",
    ]);
    let attempts = text_bytes(&[
        "attempt_id",
        "status",
        "send_state",
        "destination",
        "protocol",
        "model_id",
        "response_model_id",
        "finish_reason",
        "error_kind",
    ]);
    format!(
        "SELECT COALESCE((SELECT {metadata} FROM llm_calls WHERE call_id = ?1), 0)
              + COALESCE((SELECT SUM(attempt_bytes) FROM (
                    SELECT {attempts} AS attempt_bytes FROM llm_call_attempts WHERE call_id = ?1
                    ORDER BY attempt_index LIMIT ?2)), 0)"
    )
}

fn known(value: &mut Option<String>, allowed: &[&str]) {
    if !value
        .as_deref()
        .is_some_and(|value| allowed.contains(&value))
    {
        *value = None;
    }
}

fn sanitize_result(finish_reason: &mut Option<String>, error_kind: &mut Option<String>) {
    known(
        finish_reason,
        &[
            "stop",
            "end_turn",
            "tool_calls",
            "tool_use",
            "length",
            "max_tokens",
            "content_filter",
            "safety",
            "pause_turn",
            "refusal",
            "cancelled",
            "error",
            "completed",
            "incomplete",
            "max_output_tokens",
            "stop_sequence",
        ],
    );
    known(error_kind, call_error_kinds());
}

fn count(value: Option<i64>) -> Option<i64> {
    value.filter(|value| *value >= 0)
}

fn amount(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value >= 0.0)
}

fn destination(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.contains("://") {
        calls::destination(value)
    } else {
        calls::destination(&format!("https://{value}"))
    }
}

impl ExportCall {
    async fn read(
        mut call: ExportCallSummary,
        transaction: &mut Transaction<'_, Sqlite>,
        limit: i64,
        remaining_text_bytes: i64,
        related_text_sql: &str,
    ) -> Result<Option<Self>> {
        call.destination = destination(call.destination.as_deref());
        call.conversation_id = call
            .conversation_id
            .filter(|id| !super::call_page::blank_identifier(id));
        call.input_tokens = count(call.input_tokens);
        call.output_tokens = count(call.output_tokens);
        call.estimated_cost_usd = amount(call.estimated_cost_usd);
        if call.route == "cursor_official" {
            return Ok(Some(Self {
                call,
                metadata: None,
                attempts: Vec::new(),
                total_attempts: 0,
                omitted_attempts: 0,
            }));
        }
        let related_text_bytes: i64 = sqlx::query_scalar(related_text_sql)
            .bind(&call.call_id)
            .bind(limit)
            .fetch_one(&mut **transaction)
            .await?;
        if related_text_bytes > remaining_text_bytes {
            return Ok(None);
        }
        let mut metadata = sqlx::query_as::<_, CallMetadata>(METADATA)
            .bind(&call.call_id)
            .fetch_optional(&mut **transaction)
            .await?;
        if let Some(metadata) = &mut metadata {
            sanitize_result(&mut metadata.finish_reason, &mut metadata.error_kind);
            known(
                &mut metadata.reasoning_effort,
                crate::model::RECORDED_EFFORTS,
            );
            metadata.total_tokens = count(metadata.total_tokens);
            metadata.cache_read_tokens = count(metadata.cache_read_tokens);
            metadata.cache_write_tokens = count(metadata.cache_write_tokens);
            metadata.reasoning_tokens = count(metadata.reasoning_tokens);
        }
        let total_attempts = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM llm_call_attempts WHERE call_id = ?",
        )
        .bind(&call.call_id)
        .fetch_one(&mut **transaction)
        .await?;
        let mut attempts = sqlx::query_as::<_, ExportAttempt>(ATTEMPTS_BY_CALL)
            .bind(&call.call_id)
            .bind(limit)
            .fetch_all(&mut **transaction)
            .await?;
        for attempt in &mut attempts {
            attempt.destination = destination(attempt.destination.as_deref());
            sanitize_result(&mut attempt.finish_reason, &mut attempt.error_kind);
            attempt.input_tokens = count(attempt.input_tokens);
            attempt.output_tokens = count(attempt.output_tokens);
            attempt.total_tokens = count(attempt.total_tokens);
            attempt.cache_read_tokens = count(attempt.cache_read_tokens);
            attempt.cache_write_tokens = count(attempt.cache_write_tokens);
            attempt.reasoning_tokens = count(attempt.reasoning_tokens);
            attempt.estimated_cost_usd = amount(attempt.estimated_cost_usd);
        }
        Ok(Some(Self {
            omitted_attempts: total_attempts - attempts.len() as i64,
            call,
            metadata,
            attempts,
            total_attempts,
        }))
    }
}

impl Store {
    pub(crate) async fn write_call_export(
        &self,
        filter: CallFilter<'_>,
        writer: &mut (impl AsyncWrite + Unpin),
        cancellation: &CancellationToken,
    ) -> Result<CallExportSummary> {
        self.write_call_export_with_limits(filter, writer, cancellation, Default::default())
            .await
    }

    async fn write_call_export_with_limits(
        &self,
        filter: CallFilter<'_>,
        writer: &mut (impl AsyncWrite + Unpin),
        cancellation: &CancellationToken,
        limits: CallExportLimits,
    ) -> Result<CallExportSummary> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(Error::Cancelled),
            result = self.export_snapshot(filter, writer, limits) => result,
        }
    }

    async fn export_snapshot(
        &self,
        filter: CallFilter<'_>,
        writer: &mut (impl AsyncWrite + Unpin),
        limits: CallExportLimits,
    ) -> Result<CallExportSummary> {
        let (count_sql, calls_sql, pattern) = page_queries(&filter);
        let calls_sql = export_page(&calls_sql);
        let related_text_sql = related_text_bytes();
        let routes = serde_json::to_string(filter.routes)?;
        let models = serde_json::to_string(filter.model_ids)?;
        let start = filter.range.as_ref().map(|range| range.start);
        let end = filter.range.as_ref().map(|range| range.end);
        let mut transaction = self.pool.begin().await?;
        let total_calls = sqlx::query_scalar(&count_sql)
            .bind(filter.status)
            .bind(&pattern)
            .bind(&routes)
            .bind(start)
            .bind(end)
            .bind(&models)
            .bind(filter.source)
            .fetch_one(&mut *transaction)
            .await?;
        let mut summary = CallExportSummary {
            total_calls,
            exported_calls: 0,
            omitted_calls: total_calls,
            exported_attempts: 0,
            omitted_attempts_in_exported_calls: 0,
            truncated: false,
            truncation_reasons: Vec::new(),
            limits,
        };
        let header = format!(
            "{{\"schema_version\":1,\"exported_at_ms\":{},\"calls\":[\n",
            now_ms()
        );
        writer.write_all(header.as_bytes()).await?;
        let mut bytes = header.len();
        let call_limit = limits.calls.min(total_calls);
        'pages: while summary.exported_calls < call_limit {
            let calls = sqlx::query_as::<_, ExportPageRow>(&calls_sql)
                .bind(filter.status)
                .bind(&pattern)
                .bind(&routes)
                .bind(start)
                .bind(end)
                .bind(&models)
                .bind(filter.source)
                .bind((call_limit - summary.exported_calls).min(100))
                .bind(summary.exported_calls)
                .bind(limits.record_bytes as i64)
                .fetch_all(&mut *transaction)
                .await?;
            for call in calls {
                if call.text_bytes > limits.record_bytes as i64 {
                    summary.truncation_reasons.push("record_bytes");
                    break 'pages;
                }
                let Some(call) = ExportCall::read(
                    call.call,
                    &mut transaction,
                    limits.attempts_per_call,
                    limits.record_bytes as i64 - call.text_bytes,
                    &related_text_sql,
                )
                .await?
                else {
                    summary.truncation_reasons.push("record_bytes");
                    break 'pages;
                };
                let record = serde_json::to_vec(&call)?;
                if record.len() > limits.record_bytes {
                    summary.truncation_reasons.push("record_bytes");
                    break 'pages;
                }
                if bytes + record.len() + 2048 > limits.bytes {
                    summary.truncation_reasons.push("bytes");
                    break 'pages;
                }
                if summary.exported_calls > 0 {
                    writer.write_all(b",\n").await?;
                    bytes += 2;
                }
                writer.write_all(&record).await?;
                bytes += record.len();
                summary.exported_calls += 1;
                summary.exported_attempts += call.attempts.len() as i64;
                summary.omitted_attempts_in_exported_calls += call.omitted_attempts;
                tokio::task::yield_now().await;
            }
        }
        transaction.commit().await?;
        summary.omitted_calls = total_calls - summary.exported_calls;
        if summary.exported_calls == limits.calls && summary.omitted_calls > 0 {
            summary.truncation_reasons.push("calls");
        }
        if summary.omitted_attempts_in_exported_calls > 0 {
            summary.truncation_reasons.push("attempts_per_call");
        }
        summary.truncated = !summary.truncation_reasons.is_empty();
        writer.write_all(b"\n],\"summary\":").await?;
        writer.write_all(&serde_json::to_vec(&summary)?).await?;
        writer.write_all(b"}\n").await?;
        writer.flush().await?;
        Ok(summary)
    }
}
