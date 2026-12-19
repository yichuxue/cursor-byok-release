//! Persists provider call payloads, timing, and usage.
use sqlx::Row;

use crate::{
    model::{
        LlmCallRequest, LlmCallResponseChunk, LlmCallSummary, NewLlmCall, RecordedParameters,
        SendState, Usage,
    },
    Result,
};

use super::{now_ms, Store};

const SUMMARY_COLUMNS: &str = "call_id, run_id, conversation_id, provider_call_index, selection_reason, model_hash,
    provider_type, provider_url, request_type, request_url, model_id, response_model_id, display_name, reasoning_effort,
    fast, CASE WHEN typeof(context_window_tokens) = 'integer' AND context_window_tokens BETWEEN 1 AND 2147483647
        THEN context_window_tokens END AS context_window_tokens,
    status, send_state, finish_reason, created_at_ms, request_started_at_ms, response_headers_at_ms,
    first_event_at_ms, first_text_at_ms, first_valid_response_at_ms, finished_at_ms, queue_ms,
    ttfb_ms, ttft_ms, ttfr_ms, duration_ms, input_tokens, output_tokens, total_tokens, cache_read_tokens,
    cache_write_tokens, reasoning_tokens, CAST(estimated_cost_usd AS REAL) AS estimated_cost_usd,
    usage_json, message_count, tool_count, request_bytes, response_bytes, stream_event_count,
    http_status, error_kind, error_message, detailed";

#[derive(Clone, Debug)]
pub(crate) struct BufferedLlmChunk {
    pub(crate) seq: i64,
    pub(crate) elapsed_ms: i64,
    pub(crate) data: Vec<u8>,
}

impl BufferedLlmChunk {
    pub(crate) fn new(seq: i64, elapsed_ms: i64, data: &[u8]) -> Self {
        Self {
            seq,
            elapsed_ms,
            data: data.to_vec(),
        }
    }
}

/// What one call has measured so far. The recorder keeps it in memory and
/// flushes it to the call row; flushing again only adds what is new.
#[derive(Clone, Debug, Default)]
pub(crate) struct LlmCallMetrics {
    pub(crate) channel_grant_id: Option<i64>,
    pub(crate) deployment_grant_id: Option<i64>,
    pub(crate) request_parameters: Option<RecordedParameters>,
    /// Bytes and events received since the previous flush.
    pub(crate) response_bytes_delta: i64,
    pub(crate) stream_event_count_delta: i64,
    pub(crate) request_bytes: Option<i64>,
    pub(crate) response_model_id: Option<String>,
    pub(crate) send_state: SendState,
    pub(crate) cancelled_before_poll: bool,
    pub(crate) request_started_at_ms: Option<i64>,
    pub(crate) response_headers_at_ms: Option<i64>,
    pub(crate) ttfb_ms: Option<i64>,
    pub(crate) http_status: Option<u16>,
    pub(crate) first_event_at_ms: Option<i64>,
    pub(crate) first_valid_response_at_ms: Option<i64>,
    pub(crate) ttfr_ms: Option<i64>,
    pub(crate) first_text_at_ms: Option<i64>,
    pub(crate) ttft_ms: Option<i64>,
    pub(crate) usage: Option<Usage>,
}

impl Store {
    pub async fn detailed_logging(&self) -> Result<bool> {
        let value: String = sqlx::query_scalar(
            "SELECT value_json FROM service_settings WHERE setting_key = 'llm_detailed_logging'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(serde_json::from_str(&value)?)
    }

    pub async fn set_detailed_logging(&self, enabled: bool) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES ('llm_detailed_logging', ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(serde_json::to_string(&enabled)?)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn start_llm_call(&self, call: &NewLlmCall) -> Result<()> {
        let _write = self.writes.lock().await;
        let prices = self.call_pricing(&call.model_hash).await?;
        let now = now_ms();
        sqlx::query(
            r#"INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, selection_reason, model_hash,
                provider_type, provider_url, request_type, request_url, model_id, display_name,
                reasoning_effort, fast, context_window_tokens, status,
                created_at_ms, message_count, tool_count, detailed,
                input_per_million, output_per_million, cache_read_per_million, cache_write_per_million
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'running', ?, ?, ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&call.call_id)
        .bind(&call.run_id)
        .bind(&call.conversation_id)
        .bind(call.provider_call_index)
        .bind(call.selection_reason)
        .bind(&call.model_hash)
        .bind(call.provider_type.as_str())
        .bind(&call.provider_url)
        .bind(call.request_type.as_str())
        .bind(&call.request_url)
        .bind(&call.model_id)
        .bind(&call.display_name)
        .bind(&call.reasoning_effort)
        .bind(call.fast)
        .bind(
            call.context_window_tokens
                .and_then(|tokens| i32::try_from(tokens).ok())
                .filter(|tokens| *tokens > 0),
        )
        .bind(now)
        .bind(call.message_count as i64)
        .bind(call.tool_count as i64)
        .bind(call.detailed)
        .bind(prices.map(|rates| rates.input_per_million))
        .bind(prices.map(|rates| rates.output_per_million))
        .bind(prices.map(|rates| rates.cache_read_per_million))
        .bind(prices.map(|rates| rates.cache_write_per_million))
        .execute(&self.pool)
        .await?;
        self.call_changes.send_replace(());
        Ok(())
    }

    /// Stores the request payload of a detailed call.
    pub async fn record_llm_request(
        &self,
        call_id: &str,
        headers: &serde_json::Value,
        body_json: &str,
    ) -> Result<()> {
        let headers_json = serde_json::to_string(headers)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
             SELECT call_id, ?, ?, ? FROM llm_calls WHERE call_id = ? AND status = 'running'
             ON CONFLICT(call_id) DO UPDATE SET headers_json = excluded.headers_json,
                 body_json = excluded.body_json, byte_count = excluded.byte_count",
        )
        .bind(headers_json)
        .bind(body_json)
        .bind(body_json.len() as i64)
        .bind(call_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Stores detailed response chunks and advances the byte and event counters.
    pub(crate) async fn record_llm_chunks(
        &self,
        call_id: &str,
        chunks: &[BufferedLlmChunk],
    ) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        let mut byte_count = 0_i64;
        let mut event_count = 0_i64;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for chunk in chunks {
            let inserted = sqlx::query("INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count) SELECT ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM llm_calls WHERE call_id = ?) ON CONFLICT(call_id, seq) DO NOTHING")
                .bind(call_id)
                .bind(chunk.seq)
                .bind(chunk.elapsed_ms)
                .bind(&chunk.data)
                .bind(chunk.data.len() as i64)
                .bind(call_id)
                .execute(&mut *transaction)
                .await?;
            if inserted.rows_affected() > 0 {
                byte_count += chunk.data.len() as i64;
                event_count += 1;
            }
        }
        if event_count == 0 {
            transaction.commit().await?;
            return Ok(());
        }
        sqlx::query("UPDATE llm_calls SET first_event_at_ms = COALESCE(first_event_at_ms, ?), response_bytes = response_bytes + ?, stream_event_count = stream_event_count + ? WHERE call_id = ?")
            .bind(now_ms())
            .bind(byte_count)
            .bind(event_count)
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        Self::sync_llm_attempt_metrics_tx(&mut transaction, call_id).await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Writes the metrics measured so far. Not guarded by call status: a call
    /// whose row a finished or replaced run already closed still keeps them.
    pub(crate) async fn record_llm_call_metrics(
        &self,
        call_id: &str,
        metrics: &LlmCallMetrics,
    ) -> Result<()> {
        let snapshot = metrics.usage;
        let usage_json = snapshot.as_ref().map(serde_json::to_string).transpose()?;
        let reported = snapshot.is_some();
        let usage = snapshot.unwrap_or_default();
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if metrics.cancelled_before_poll {
            sqlx::query(
                "UPDATE llm_calls SET send_state = 'failed_before_send',
                 request_started_at_ms = NULL, queue_ms = NULL
                 WHERE call_id = ? AND send_state = 'send_started' AND response_headers_at_ms IS NULL",
            )
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        }
        let updated = sqlx::query(
            "UPDATE llm_calls SET
                send_state = CASE WHEN ? != 'unknown' THEN ? ELSE send_state END,
                request_started_at_ms = CASE WHEN ? = 'failed_before_send' THEN NULL ELSE COALESCE(request_started_at_ms, ?) END,
                queue_ms = CASE WHEN ? = 'failed_before_send' THEN NULL ELSE COALESCE(queue_ms, MAX(0, ? - created_at_ms)) END,
                request_bytes = COALESCE(?, request_bytes),
                response_model_id = COALESCE(response_model_id, ?),
                response_headers_at_ms = COALESCE(response_headers_at_ms, ?),
                ttfb_ms = COALESCE(ttfb_ms, ?),
                http_status = COALESCE(?, http_status),
                first_event_at_ms = COALESCE(first_event_at_ms, ?),
                first_valid_response_at_ms = COALESCE(first_valid_response_at_ms, ?),
                ttfr_ms = COALESCE(ttfr_ms, ?),
                first_text_at_ms = COALESCE(first_text_at_ms, ?),
                ttft_ms = COALESCE(ttft_ms, ?),
                response_bytes = response_bytes + ?,
                stream_event_count = stream_event_count + ?,
                input_tokens = CASE WHEN ? THEN ? ELSE input_tokens END,
                output_tokens = CASE WHEN ? THEN ? ELSE output_tokens END,
                total_tokens = CASE WHEN ? THEN ? ELSE total_tokens END,
                cache_read_tokens = CASE WHEN ? THEN ? ELSE cache_read_tokens END,
                cache_write_tokens = CASE WHEN ? THEN ? ELSE cache_write_tokens END,
                reasoning_tokens = CASE WHEN ? THEN ? ELSE reasoning_tokens END,
                usage_json = COALESCE(?, usage_json)
             WHERE call_id = ?",
        )
        .bind(metrics.send_state)
        .bind(metrics.send_state)
        .bind(metrics.send_state)
        .bind(metrics.request_started_at_ms)
        .bind(metrics.send_state)
        .bind(metrics.request_started_at_ms)
        .bind(metrics.request_bytes)
        .bind(&metrics.response_model_id)
        .bind(metrics.response_headers_at_ms)
        .bind(metrics.ttfb_ms)
        .bind(metrics.http_status.map(i64::from))
        .bind(metrics.first_event_at_ms)
        .bind(metrics.first_valid_response_at_ms)
        .bind(metrics.ttfr_ms)
        .bind(metrics.first_text_at_ms)
        .bind(metrics.ttft_ms)
        .bind(metrics.response_bytes_delta)
        .bind(metrics.stream_event_count_delta)
        .bind(reported)
        .bind(as_i64(usage.input_tokens))
        .bind(reported)
        .bind(as_i64(usage.output_tokens))
        .bind(reported)
        .bind(as_i64(usage.total_tokens))
        .bind(reported)
        .bind(as_i64(usage.cache_read_tokens))
        .bind(reported)
        .bind(as_i64(usage.cache_write_tokens))
        .bind(reported)
        .bind(as_i64(usage.reasoning_tokens))
        .bind(usage_json)
        .bind(call_id)
        .execute(&mut *transaction)
        .await?;
        Self::sync_llm_attempt_metrics_tx(&mut transaction, call_id).await?;
        transaction.commit().await?;
        if updated.rows_affected() > 0 {
            self.call_changes.send_replace(());
        }
        Ok(())
    }

    pub async fn finish_llm_call(
        &self,
        call_id: &str,
        status: &str,
        finish_reason: Option<&str>,
        elapsed_ms: i64,
        error_kind: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let updated = sqlx::query("UPDATE llm_calls SET status = ?, finish_reason = ?, finished_at_ms = ?, duration_ms = ?, error_kind = ?, error_message = ? WHERE call_id = ? AND status = 'running'")
            .bind(status)
            .bind(finish_reason)
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(error_kind)
            .bind(error_message)
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        Self::finish_llm_attempts_tx(&mut transaction, call_id).await?;
        transaction.commit().await?;
        if updated.rows_affected() > 0 {
            self.call_changes.send_replace(());
        }
        Ok(())
    }

    pub async fn llm_calls(&self, limit: i64) -> Result<Vec<LlmCallSummary>> {
        let rows = sqlx::query(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM llm_calls ORDER BY created_at_ms DESC LIMIT ?"
        ))
        .bind(limit.clamp(1, 5_000))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(summary_from_row).collect()
    }

    pub async fn llm_call(&self, call_id: &str) -> Result<Option<LlmCallSummary>> {
        sqlx::query(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM llm_calls WHERE call_id = ?"
        ))
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await?
        .map(summary_from_row)
        .transpose()
    }

    pub async fn llm_call_request(&self, call_id: &str) -> Result<Option<LlmCallRequest>> {
        let row = sqlx::query(
            "SELECT headers_json, body_json, byte_count FROM llm_call_requests WHERE call_id = ?",
        )
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(LlmCallRequest {
                headers: serde_json::from_str(row.try_get("headers_json")?)?,
                body: serde_json::from_str(row.try_get("body_json")?)?,
                byte_count: row.try_get("byte_count")?,
            })
        })
        .transpose()
    }

    pub async fn llm_call_chunks(&self, call_id: &str) -> Result<Vec<LlmCallResponseChunk>> {
        let rows = sqlx::query("SELECT seq, received_offset_ms, data, byte_count FROM llm_call_response_chunks WHERE call_id = ? ORDER BY seq")
            .bind(call_id)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(LlmCallResponseChunk {
                    seq: row.try_get("seq")?,
                    received_offset_ms: row.try_get("received_offset_ms")?,
                    data: String::from_utf8_lossy(&row.try_get::<Vec<u8>, _>("data")?).into_owned(),
                    byte_count: row.try_get("byte_count")?,
                })
            })
            .collect()
    }
}

fn as_i64(value: Option<u64>) -> Option<i64> {
    value.map(|value| value.min(i64::MAX as u64) as i64)
}

fn summary_from_row(row: sqlx::sqlite::SqliteRow) -> Result<LlmCallSummary> {
    let usage = row.try_get::<Option<String>, _>("usage_json")?;
    Ok(LlmCallSummary {
        call_id: row.try_get("call_id")?,
        run_id: row.try_get("run_id")?,
        conversation_id: row.try_get("conversation_id")?,
        provider_call_index: row.try_get("provider_call_index")?,
        selection_reason: row.try_get("selection_reason")?,
        model_hash: row.try_get("model_hash")?,
        provider_type: row.try_get("provider_type")?,
        provider_url: row.try_get("provider_url")?,
        request_type: row.try_get("request_type")?,
        request_url: row.try_get("request_url")?,
        model_id: row.try_get("model_id")?,
        response_model_id: row.try_get("response_model_id")?,
        display_name: row.try_get("display_name")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        fast: Some(row.try_get("fast")?),
        context_window_tokens: row.try_get("context_window_tokens")?,
        status: row.try_get("status")?,
        send_state: row.try_get("send_state")?,
        finish_reason: row.try_get("finish_reason")?,
        created_at_ms: row.try_get("created_at_ms")?,
        request_started_at_ms: row.try_get("request_started_at_ms")?,
        response_headers_at_ms: row.try_get("response_headers_at_ms")?,
        first_event_at_ms: row.try_get("first_event_at_ms")?,
        first_text_at_ms: row.try_get("first_text_at_ms")?,
        first_valid_response_at_ms: row.try_get("first_valid_response_at_ms")?,
        finished_at_ms: row.try_get("finished_at_ms")?,
        queue_ms: row.try_get("queue_ms")?,
        ttfb_ms: row.try_get("ttfb_ms")?,
        ttft_ms: row.try_get("ttft_ms")?,
        ttfr_ms: row.try_get("ttfr_ms")?,
        duration_ms: row.try_get("duration_ms")?,
        input_tokens: row.try_get("input_tokens")?,
        output_tokens: row.try_get("output_tokens")?,
        total_tokens: row.try_get("total_tokens")?,
        cache_read_tokens: row.try_get("cache_read_tokens")?,
        cache_write_tokens: row.try_get("cache_write_tokens")?,
        reasoning_tokens: row.try_get("reasoning_tokens")?,
        estimated_cost_usd: row.try_get("estimated_cost_usd")?,
        usage: usage
            .map(|value| serde_json::from_str(&value))
            .transpose()?,
        message_count: row.try_get("message_count")?,
        tool_count: row.try_get("tool_count")?,
        request_bytes: row.try_get("request_bytes")?,
        response_bytes: row.try_get("response_bytes")?,
        stream_event_count: row.try_get("stream_event_count")?,
        http_status: row.try_get("http_status")?,
        error_kind: row.try_get("error_kind")?,
        error_message: row.try_get("error_message")?,
        detailed: row.try_get("detailed")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProviderType;

    fn pricing_call(id: &str, kind: ProviderType) -> NewLlmCall {
        NewLlmCall {
            call_id: id.into(),
            run_id: id.into(),
            conversation_id: id.into(),
            provider_call_index: 0,
            selection_reason: None,
            model_hash: id.into(),
            provider_type: kind,
            provider_url: String::new(),
            request_type: kind,
            request_url: String::new(),
            model_id: id.into(),
            display_name: id.into(),
            reasoning_effort: None,
            fast: false,
            context_window_tokens: None,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        }
    }

    #[tokio::test]
    async fn replayed_chunk_batches_only_count_new_sequences() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("chunks.db").display());
        let store = Store::connect(&url).await.unwrap();
        let call = pricing_call("replayed-chunks", ProviderType::OpenAiChat);
        store.start_llm_call(&call).await.unwrap();
        let chunks = [
            BufferedLlmChunk::new(0, 1, b"first"),
            BufferedLlmChunk::new(1, 2, b"second"),
        ];
        for batch in [&chunks[..1], &chunks[..], &chunks[..]] {
            store.record_llm_chunks(&call.call_id, batch).await.unwrap();
        }
        let saved = store.llm_call(&call.call_id).await.unwrap().unwrap();
        assert_eq!(saved.response_bytes, 11);
        assert_eq!(saved.stream_event_count, 2);
        assert_eq!(store.llm_call_chunks(&call.call_id).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn costs_use_start_time_rates_even_after_changes_late_usage_and_restart() {
        use crate::store::TokenPricingSettings;

        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("prices.db").display());
        let store = Store::connect(&url).await.unwrap();
        store
            .start_llm_call(&pricing_call("first", ProviderType::OpenAiChat))
            .await
            .unwrap();
        let rates = TokenPricingSettings {
            input_per_million: 2.0,
            output_per_million: 4.0,
            cache_read_per_million: 1.0,
            cache_write_per_million: 3.0,
        };
        store.set_pricing_settings(rates).await.unwrap();
        store
            .start_llm_call(&pricing_call("second", ProviderType::Anthropic))
            .await
            .unwrap();
        store
            .start_llm_call(&pricing_call("third", ProviderType::OpenAiResponses))
            .await
            .unwrap();
        for (id, input) in [
            ("first", Some(2_000_000)),
            ("second", Some(1_000_000)),
            ("third", None),
        ] {
            store
                .finish_llm_call(id, "completed", None, 10, None, None)
                .await
                .unwrap();
            store
                .record_llm_call_metrics(
                    id,
                    &LlmCallMetrics {
                        usage: Some(Usage {
                            input_tokens: input,
                            output_tokens: Some(1_000_000),
                            cache_read_tokens: Some(500_000),
                            cache_write_tokens: Some(500_000),
                            reasoning_tokens: Some(500_000),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        store
            .set_pricing_settings(TokenPricingSettings::default())
            .await
            .unwrap();
        store.close().await;
        let store = Store::connect(&url).await.unwrap();
        let page = store.call_page(1, 20, Default::default()).await.unwrap();
        assert_eq!(page.total, 3);
        for (id, cost) in [
            ("first", Some(33.375)),
            ("second", Some(8.0)),
            ("third", None),
        ] {
            let call = store.llm_call(id).await.unwrap().unwrap();
            let row = page.calls.iter().find(|call| call.call_id == id).unwrap();
            assert_eq!(call.estimated_cost_usd, cost);
            assert_eq!(row.estimated_cost_usd, cost);
            assert_eq!(call.reasoning_tokens, Some(500_000));
        }
        let totals = store
            .overview(None, None, None, None)
            .await
            .unwrap()
            .metrics;
        assert_eq!(totals.unknown_cost_calls, 1);
        assert_eq!(totals.estimated_cost_usd, 41.375);
        assert_eq!(totals.estimated_cache_cost_usd, 5.375);
        assert_eq!(totals.estimated_saved_cost_usd, 2.75);
        let filtered = store
            .overview(None, None, Some(r#"["second"]"#), None)
            .await
            .unwrap();
        assert_eq!(filtered.metrics.estimated_cost_usd, 8.0);
        assert_eq!(filtered.metrics.unknown_cost_calls, 0);
        store.close().await;
    }

    #[tokio::test]
    async fn malformed_rates_leave_complete_usage_unpriced_even_after_repair() {
        use crate::store::TokenPricingSettings;

        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("rates.db").display());
        let store = Store::connect(&url).await.unwrap();
        let negative = TokenPricingSettings {
            cache_write_per_million: -1.0,
            ..Default::default()
        };
        for (id, raw) in [
            ("partial", "{}".into()),
            ("negative", serde_json::to_string(&negative).unwrap()),
        ] {
            sqlx::query(
                "INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
                 VALUES ('token_pricing', ?, 0)
                 ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json",
            )
            .bind(raw)
            .execute(store.pool())
            .await
            .unwrap();
            store
                .start_llm_call(&pricing_call(id, ProviderType::OpenAiChat))
                .await
                .unwrap();
        }
        store
            .set_pricing_settings(TokenPricingSettings::default())
            .await
            .unwrap();
        for id in ["partial", "negative"] {
            store
                .record_llm_call_metrics(
                    id,
                    &LlmCallMetrics {
                        usage: Some(Usage {
                            input_tokens: Some(10),
                            output_tokens: Some(2),
                            cache_read_tokens: Some(4),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let call = store.llm_call(id).await.unwrap().unwrap();
            assert_eq!(call.estimated_cost_usd, None);
        }
        let totals = store
            .overview(None, None, None, None)
            .await
            .unwrap()
            .metrics;
        assert_eq!(totals.unknown_cost_calls, 2);
        assert_eq!(totals.unknown_usage_calls, 0);
        assert_eq!(totals.token_usage, 24);
        assert_eq!(totals.estimated_cost_usd, 0.0);
        assert_eq!(totals.estimated_cache_cost_usd, 0.0);
        assert_eq!(totals.estimated_saved_cost_usd, 0.0);
        store.close().await;
    }

    #[tokio::test]
    async fn uncatalogued_calls_record_without_a_model_config_row() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let model_hash = "removed-model-hash";
        store
            .start_llm_call(&NewLlmCall {
                call_id: "uncatalogued-call".into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                selection_reason: None,
                model_hash: model_hash.into(),
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.invalid/v1".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.invalid/v1/chat/completions".into(),
                model_id: "gpt-test".into(),
                display_name: "GPT Test".into(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            })
            .await
            .unwrap();
        store
            .finish_llm_call("uncatalogued-call", "completed", None, 10, None, None)
            .await
            .unwrap();
        let overview = store
            .overview(None, None, Some(&format!("[\"{model_hash}\"]")), None)
            .await
            .unwrap();
        assert_eq!(overview.metrics.llm_calls, 1);
        assert_eq!(overview.metrics.successful_calls, 1);
    }
}
