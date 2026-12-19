use sqlx::{Sqlite, Transaction};

use crate::{
    model::{LlmCallAttempt, SendState},
    Error, Result,
};

use super::{now_ms, LlmCallMetrics, Store};

#[cfg(test)]
mod tests;

pub(super) const ATTEMPTS_BY_CALL: &str = "SELECT attempt_id, attempt_index,
    CASE WHEN deployment_grant_id IS NULL AND typeof(channel_grant_id) = 'integer' AND channel_grant_id > 0
         THEN channel_grant_id END AS channel_grant_id,
    CASE WHEN channel_grant_id IS NULL AND typeof(deployment_grant_id) = 'integer' AND deployment_grant_id > 0
         THEN deployment_grant_id END AS deployment_grant_id,
    status, send_state, destination, protocol, model_id, response_model_id,
    CASE WHEN send_state IN ('send_started', 'response_received') AND typeof(max_output_tokens) = 'integer'
              AND max_output_tokens BETWEEN 1 AND 2147483647 THEN max_output_tokens END AS max_output_tokens,
    created_at_ms, request_started_at_ms,
    response_headers_at_ms, first_event_at_ms, first_text_at_ms, finished_at_ms,
    duration_ms, ttfb_ms, ttft_ms, http_status, finish_reason, error_kind, request_bytes,
    response_bytes, stream_event_count, input_tokens, fresh_input_tokens, output_tokens, total_tokens,
    cache_read_tokens, cache_write_tokens, reasoning_tokens,
    input_per_million, output_per_million, cache_read_per_million, cache_write_per_million,
    CAST(estimated_cost_usd AS REAL) AS estimated_cost_usd
    FROM llm_call_attempts WHERE call_id = ? ORDER BY attempt_index LIMIT ?";

impl Store {
    pub(crate) async fn start_llm_attempt(
        &self,
        call_id: &str,
        destination: Option<&str>,
        metrics: &LlmCallMetrics,
        error_kind: Option<&str>,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id = ?")
                .bind(call_id)
                .fetch_optional(&mut *transaction)
                .await?;
        if status.as_deref().is_some_and(|status| status != "running") {
            return Err(Error::Cancelled);
        }
        let previous_sent: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM llm_call_attempts
             WHERE call_id = ? AND send_state != 'failed_before_send')",
        )
        .bind(call_id)
        .fetch_one(&mut *transaction)
        .await?;
        if previous_sent {
            return Err(Error::Provider(
                "refusing to resend a model call whose previous delivery is uncertain".into(),
            ));
        }
        sqlx::query(
            "UPDATE llm_call_attempts SET status = 'error', finished_at_ms = ?,
             duration_ms = MAX(0, ? - created_at_ms), error_kind = COALESCE(error_kind, 'configuration')
             WHERE call_id = ? AND status = 'running' AND send_state = 'failed_before_send'",
        )
        .bind(now_ms())
        .bind(now_ms())
        .bind(call_id)
        .execute(&mut *transaction)
        .await?;
        let parameters = metrics.request_parameters.as_ref();
        let max_output_tokens = match metrics.send_state {
            SendState::SendStarted | SendState::ResponseReceived => parameters
                .and_then(|values| values.max_output_tokens)
                .filter(|tokens| (1..=i64::from(i32::MAX)).contains(tokens)),
            SendState::Unknown | SendState::FailedBeforeSend => None,
        };
        sqlx::query(
            "UPDATE llm_calls SET send_state = ?,
                request_started_at_ms = COALESCE(request_started_at_ms, ?),
                queue_ms = COALESCE(queue_ms, MAX(0, ? - created_at_ms)),
                request_bytes = COALESCE(?, request_bytes),
                reasoning_effort = CASE WHEN ? THEN ? ELSE reasoning_effort END,
                fast = COALESCE(?, fast)
             WHERE call_id = ?",
        )
        .bind(metrics.send_state)
        .bind(metrics.request_started_at_ms)
        .bind(metrics.request_started_at_ms)
        .bind(metrics.request_bytes)
        .bind(parameters.is_some())
        .bind(parameters.and_then(|values| values.reasoning_effort.as_deref()))
        .bind(parameters.map(|values| values.fast))
        .bind(call_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO llm_call_attempts(
                attempt_id, call_id, attempt_index, channel_grant_id, deployment_grant_id,
                status, send_state, destination,
                protocol, model_id, max_output_tokens, created_at_ms, request_started_at_ms, request_bytes,
                finished_at_ms, duration_ms, error_kind,
                input_per_million, output_per_million, cache_read_per_million, cache_write_per_million
             ) SELECT ?, call_id,
                COALESCE((SELECT MAX(attempt_index) FROM llm_call_attempts WHERE call_id = ?), 0) + 1,
                ?, ?, CASE WHEN ? = 'failed_before_send' THEN 'error' ELSE 'running' END,
                ?, ?, request_type, model_id, ?, ?, ?, ?, ?, ?, ?,
                input_per_million, output_per_million, cache_read_per_million, cache_write_per_million
             FROM llm_calls WHERE call_id = ? AND status = 'running'",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(call_id)
        .bind(metrics.channel_grant_id)
        .bind(metrics.deployment_grant_id)
        .bind(metrics.send_state)
        .bind(metrics.send_state)
        .bind(destination)
        .bind(max_output_tokens)
        .bind(now_ms())
        .bind(metrics.request_started_at_ms)
        .bind(metrics.request_bytes)
        .bind(error_kind.map(|_| now_ms()))
        .bind(error_kind.map(|_| 0_i64))
        .bind(error_kind)
        .bind(call_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        self.call_changes.send_replace(());
        Ok(())
    }

    pub(super) async fn sync_llm_attempt_metrics_tx(
        transaction: &mut Transaction<'_, Sqlite>,
        call_id: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE llm_call_attempts SET (
                send_state, max_output_tokens, request_started_at_ms, response_headers_at_ms,
                first_event_at_ms, first_text_at_ms, ttfb_ms, ttft_ms, http_status,
                response_model_id, request_bytes, response_bytes, stream_event_count,
                input_tokens, output_tokens, total_tokens, cache_read_tokens,
                cache_write_tokens, reasoning_tokens
             ) = (SELECT
                send_state, CASE WHEN send_state IN ('send_started', 'response_received')
                                 THEN llm_call_attempts.max_output_tokens END,
                request_started_at_ms, response_headers_at_ms,
                first_event_at_ms, first_text_at_ms,
                MAX(0, response_headers_at_ms - request_started_at_ms),
                MAX(0, first_text_at_ms - request_started_at_ms), http_status,
                response_model_id, request_bytes, response_bytes, stream_event_count,
                input_tokens, output_tokens, total_tokens, cache_read_tokens,
                cache_write_tokens, reasoning_tokens
             FROM llm_calls WHERE call_id = ?)
             WHERE attempt_id = (SELECT attempt_id FROM llm_call_attempts
                                 WHERE call_id = ? ORDER BY attempt_index DESC LIMIT 1)",
        )
        .bind(call_id)
        .bind(call_id)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }

    pub(super) async fn finish_llm_attempts_tx(
        transaction: &mut Transaction<'_, Sqlite>,
        call_id: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE llm_call_attempts SET (
                status, finished_at_ms, finish_reason, error_kind
             ) = (SELECT status, finished_at_ms, finish_reason, error_kind
                  FROM llm_calls WHERE call_id = ?),
                duration_ms = MAX(0, (SELECT finished_at_ms FROM llm_calls WHERE call_id = ?) - created_at_ms)
             WHERE call_id = ? AND status = 'running'",
        )
        .bind(call_id)
        .bind(call_id)
        .bind(call_id)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }

    pub async fn llm_call_attempts(&self, call_id: &str) -> Result<Vec<LlmCallAttempt>> {
        Ok(sqlx::query_as(ATTEMPTS_BY_CALL)
            .bind(call_id)
            .bind(-1_i64)
            .fetch_all(&self.pool)
            .await?)
    }
}
