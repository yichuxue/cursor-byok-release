//! Usage aggregates for the desktop overview.
//!
//! Port of cursor-byok `server/src/store/overview.rs`. The query is read-only
//! and fills a contiguous bucket series so the charts never have to invent
//! empty days themselves.

use std::collections::BTreeMap;

use chrono::Utc;
use nsh_core::prelude::*;
use sqlx::{Row, SqlitePool};

const OVERVIEW_DAYS: u64 = 365;
const MAX_RANGE_BUCKETS: i64 = 60;
const MAX_EXPLICIT_BUCKETS: i64 = 1440;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// Totals over the selected range. In-flight calls are counted separately in
/// `running_calls` and excluded from `llm_calls`.
#[derive(Debug, Clone, PartialEq, Default, JsObject)]
pub struct OverviewMetrics {
    /// Finished calls (`status != running`).
    pub llm_calls: i64,
    /// Calls that ended `completed`.
    pub successful_calls: i64,
    /// Calls that ended `error`.
    pub failed_calls: i64,
    /// Calls that ended `cancelled`.
    pub cancelled_calls: i64,
    /// Calls reconciled as `interrupted` after process exit/restart.
    pub interrupted_calls: i64,
    /// Calls currently in `running` state.
    pub running_calls: i64,
    /// Prompt plus output tokens.
    pub token_usage: i64,
    /// Fresh input plus cache read and cache write.
    pub prompt_tokens: i64,
    /// Input tokens after cache is taken out, as billed.
    pub input_tokens: i64,
    /// Tokens served from cache.
    pub cache_read_tokens: i64,
    /// Tokens written to cache.
    pub cache_write_tokens: i64,
    /// Completion tokens.
    pub output_tokens: i64,
    /// Sum of snapshotted per-call costs in US dollars (`None` when no call has a recorded cost).
    pub estimated_cost_usd: Option<f64>,
}

/// How wide each bar in the token series is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PropEnum)]
pub enum TokenUsageGranularity {
    Minute,
    Hour,
    #[default]
    Day,
}

/// One filled bucket of the token series. Empty buckets are present with
/// zeros so the chart's x axis stays contiguous.
#[derive(Debug, Clone, PartialEq, Eq, Default, JsObject)]
pub struct TokenUsageBucket {
    /// Inclusive start of this bucket, Unix milliseconds.
    pub bucket_start_ms: i64,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub output_tokens: i64,
}

/// Dashboard payload: totals plus a contiguous token series.
#[derive(Debug, Clone, PartialEq, Default, JsObject)]
pub struct Overview {
    pub metrics: OverviewMetrics,
    pub token_usage_granularity: TokenUsageGranularity,
    pub token_usage_series: Vec<TokenUsageBucket>,
}

/// Aggregates usage from `pool`. Callers that cannot open the store map
/// the error to an empty overview themselves.
pub(crate) async fn query(
    pool: &SqlitePool,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    model_hashes: &[String],
    bucket_ms: Option<i64>,
) -> Result<Overview, sqlx::Error> {
    let filter = model_filter(model_hashes);
    let range = RangeFilter {
        start_ms,
        end_ms,
        model_hashes_json: filter.as_deref(),
    };
    let metrics = load_metrics(pool, range).await?;
    let (token_usage_granularity, token_usage_series) = load_series(pool, range, bucket_ms).await?;
    Ok(Overview {
        metrics,
        token_usage_granularity,
        token_usage_series,
    })
}

#[derive(Clone, Copy)]
struct RangeFilter<'a> {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    model_hashes_json: Option<&'a str>,
}

const EXCLUDE_NON_BYOK_SQL: &str = "run_id NOT LIKE 'model-test%' AND call_id NOT LIKE 'model-test-%' AND run_id != 'cursor-official' AND call_id NOT LIKE 'cursor:%' AND provider_type != 'cursor'";

async fn load_metrics(
    pool: &SqlitePool,
    range: RangeFilter<'_>,
) -> Result<OverviewMetrics, sqlx::Error> {
    let call_row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT
                COALESCE(SUM(status != 'running'), 0) AS llm_calls,
                COALESCE(SUM(status = 'completed'), 0) AS successful_calls,
                COALESCE(SUM(status NOT IN ('running', 'completed', 'cancelled', 'interrupted')), 0) AS failed_calls,
                COALESCE(SUM(status = 'cancelled'), 0) AS cancelled_calls,
                COALESCE(SUM(status = 'interrupted'), 0) AS interrupted_calls,
                COALESCE(SUM(status = 'running'), 0) AS running_calls
             FROM llm_calls
             WHERE {EXCLUDE_NON_BYOK_SQL}
               AND (? IS NULL OR created_at_ms >= ?)
               AND (? IS NULL OR created_at_ms < ?)
               AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))"
    )))
    .bind(range.start_ms)
    .bind(range.start_ms)
    .bind(range.end_ms)
    .bind(range.end_ms)
    .bind(range.model_hashes_json)
    .bind(range.model_hashes_json)
    .fetch_one(pool)
    .await?;
    let token_row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT
                COALESCE(SUM({fresh_input}), 0) AS input_tokens,
                COALESCE(SUM(COALESCE(cache_read_tokens, 0)), 0) AS cache_read_tokens,
                COALESCE(SUM(COALESCE(cache_write_tokens, 0)), 0) AS cache_write_tokens,
                COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens,
                SUM(estimated_cost_usd) AS estimated_cost_usd
             FROM llm_calls
             WHERE {EXCLUDE_NON_BYOK_SQL}
               AND (? IS NULL OR created_at_ms >= ?)
               AND (? IS NULL OR created_at_ms < ?)
               AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))",
        fresh_input = fresh_input_sql(),
    )))
    .bind(range.start_ms)
    .bind(range.start_ms)
    .bind(range.end_ms)
    .bind(range.end_ms)
    .bind(range.model_hashes_json)
    .bind(range.model_hashes_json)
    .fetch_one(pool)
    .await?;
    let input_tokens = non_negative(token_row.try_get("input_tokens")?);
    let cache_read_tokens = non_negative(token_row.try_get("cache_read_tokens")?);
    let cache_write_tokens = non_negative(token_row.try_get("cache_write_tokens")?);
    let output_tokens = non_negative(token_row.try_get("output_tokens")?);
    let estimated_cost_usd = token_row
        .try_get::<Option<f64>, _>("estimated_cost_usd")?
        .map(non_negative_f64);
    let prompt_tokens = saturating_sum(&[input_tokens, cache_read_tokens, cache_write_tokens]);
    Ok(OverviewMetrics {
        llm_calls: call_row.try_get("llm_calls")?,
        successful_calls: call_row.try_get("successful_calls")?,
        failed_calls: call_row.try_get("failed_calls")?,
        cancelled_calls: call_row.try_get("cancelled_calls")?,
        interrupted_calls: call_row.try_get("interrupted_calls")?,
        running_calls: call_row.try_get("running_calls")?,
        token_usage: prompt_tokens.saturating_add(output_tokens),
        prompt_tokens,
        input_tokens,
        cache_read_tokens,
        cache_write_tokens,
        output_tokens,
        estimated_cost_usd,
    })
}

async fn load_series(
    pool: &SqlitePool,
    range: RangeFilter<'_>,
    requested_bucket_ms: Option<i64>,
) -> Result<(TokenUsageGranularity, Vec<TokenUsageBucket>), sqlx::Error> {
    let (granularity, bucket_ms, series_start_ms, bucket_count) =
        token_usage_buckets(range.start_ms, range.end_ms, requested_bucket_ms);
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT
                (created_at_ms / {bucket_ms}) * {bucket_ms} AS bucket_start_ms,
                COALESCE(SUM({fresh_input}), 0) AS input_tokens,
                COALESCE(SUM(COALESCE(cache_read_tokens, 0)), 0) AS cache_read_tokens,
                COALESCE(SUM(COALESCE(cache_write_tokens, 0)), 0) AS cache_write_tokens,
                COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
             FROM llm_calls
             WHERE {EXCLUDE_NON_BYOK_SQL}
               AND created_at_ms >= ?
               AND (? IS NULL OR created_at_ms < ?)
               AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))
             GROUP BY bucket_start_ms
             ORDER BY bucket_start_ms",
        fresh_input = fresh_input_sql(),
    )))
    .bind(
        range
            .start_ms
            .unwrap_or(series_start_ms)
            .max(series_start_ms),
    )
    .bind(range.end_ms)
    .bind(range.end_ms)
    .bind(range.model_hashes_json)
    .bind(range.model_hashes_json)
    .fetch_all(pool)
    .await?;
    let mut recorded = BTreeMap::new();
    for row in rows {
        let bucket_start_ms: i64 = row.try_get("bucket_start_ms")?;
        recorded.insert(
            bucket_start_ms,
            TokenUsageBucket {
                bucket_start_ms,
                input_tokens: non_negative(row.try_get("input_tokens")?),
                cache_read_tokens: non_negative(row.try_get("cache_read_tokens")?),
                cache_write_tokens: non_negative(row.try_get("cache_write_tokens")?),
                output_tokens: non_negative(row.try_get("output_tokens")?),
            },
        );
    }
    let series = (0..bucket_count)
        .map(|offset| series_start_ms.saturating_add(offset.saturating_mul(bucket_ms)))
        .map(|bucket_start_ms| {
            recorded
                .remove(&bucket_start_ms)
                .unwrap_or(TokenUsageBucket {
                    bucket_start_ms,
                    ..TokenUsageBucket::default()
                })
        })
        .collect();
    Ok((granularity, series))
}

fn model_filter(model_hashes: &[String]) -> Option<String> {
    if model_hashes.is_empty() {
        return None;
    }
    Some(serde_json::to_string(model_hashes).unwrap_or_else(|_| "[]".into()))
}

fn token_usage_buckets(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    requested_bucket_ms: Option<i64>,
) -> (TokenUsageGranularity, i64, i64, i64) {
    if let (Some(start_ms), Some(end_ms)) = (start_ms, end_ms) {
        let duration_ms = end_ms.saturating_sub(start_ms).max(1);
        let explicit_bucket_ms = requested_bucket_ms.filter(|bucket_ms| *bucket_ms >= MINUTE_MS);
        let bucket_ms = explicit_bucket_ms.unwrap_or({
            if duration_ms <= HOUR_MS {
                MINUTE_MS
            } else if duration_ms <= MAX_RANGE_BUCKETS * HOUR_MS {
                HOUR_MS
            } else {
                DAY_MS
            }
        });
        let granularity = if bucket_ms < HOUR_MS {
            TokenUsageGranularity::Minute
        } else if bucket_ms < DAY_MS {
            TokenUsageGranularity::Hour
        } else {
            TokenUsageGranularity::Day
        };
        let max_buckets = if explicit_bucket_ms.is_some() {
            MAX_EXPLICIT_BUCKETS
        } else {
            MAX_RANGE_BUCKETS
        };
        let last_bucket_ms = end_ms.saturating_sub(1).div_euclid(bucket_ms) * bucket_ms;
        let first_bucket_ms = start_ms.div_euclid(bucket_ms) * bucket_ms;
        let bucket_count =
            ((last_bucket_ms - first_bucket_ms).div_euclid(bucket_ms) + 1).clamp(1, max_buckets);
        let series_start_ms =
            last_bucket_ms.saturating_sub((bucket_count - 1).saturating_mul(bucket_ms));
        return (granularity, bucket_ms, series_start_ms, bucket_count);
    }

    let today_start_ms = Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map_or(0, |value| value.and_utc().timestamp_millis());
    let series_start_ms = today_start_ms.saturating_sub(
        i64::try_from(OVERVIEW_DAYS - 1)
            .unwrap_or(0)
            .saturating_mul(DAY_MS),
    );
    (
        TokenUsageGranularity::Day,
        DAY_MS,
        series_start_ms,
        i64::try_from(OVERVIEW_DAYS).unwrap_or(0),
    )
}

/// Fresh (non-cache) input tokens.
///
/// Anthropic records `input_tokens` exclusive of cache and sets
/// `context_input_tokens = input + cache_read + cache_write` in `usage_json`.
/// OpenAI-style records include cache in `input_tokens`. nsh currently stores
/// `request_type` as `"custom"` for every Magpie call, so the SQL treats a row
/// as exclusive when `request_type = 'anthropic'`, when
/// `usage_json.context_input_tokens > input_tokens`, or when input is already
/// smaller than cache.
fn fresh_input_sql() -> &'static str {
    "CASE
        WHEN request_type = 'anthropic'
          OR COALESCE(json_extract(usage_json, '$.context_input_tokens'), 0)
             > COALESCE(input_tokens, 0)
          OR COALESCE(input_tokens, 0)
             < COALESCE(cache_read_tokens, 0) + COALESCE(cache_write_tokens, 0)
        THEN MAX(0, COALESCE(input_tokens, 0))
        ELSE MAX(0, COALESCE(input_tokens, 0)
            - COALESCE(cache_read_tokens, 0)
            - COALESCE(cache_write_tokens, 0))
     END"
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

fn non_negative_f64(value: f64) -> f64 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

fn saturating_sum(values: &[i64]) -> i64 {
    values
        .iter()
        .fold(0_i64, |total, value| total.saturating_add(*value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::{CallOutcome, CallStore, NewLlmCall};
    use crate::model::Usage;

    fn sample(call_id: &str, model_id: &str, request_type: &str) -> NewLlmCall {
        NewLlmCall {
            call_id: call_id.into(),
            run_id: format!("run-{call_id}"),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: format!("custom:test-provider/{model_id}"),
            provider_type: "custom".into(),
            provider_url: "custom://test-provider".into(),
            request_type: request_type.into(),
            request_url: "custom://test-provider".into(),
            model_id: model_id.into(),
            display_name: model_id.into(),
            reasoning_effort: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        }
    }

    async fn finish_with_usage(
        store: &CallStore,
        call_id: &str,
        usage: Usage,
        outcome: CallOutcome<'_>,
    ) {
        store.record_llm_usage(call_id, usage).await.unwrap();
        store.finish_llm_call(call_id, outcome).await.unwrap();
    }

    #[test]
    fn buckets_without_a_range_cover_365_days() {
        let (granularity, bucket_ms, _, count) = token_usage_buckets(None, None, None);
        assert_eq!(granularity, TokenUsageGranularity::Day);
        assert_eq!(bucket_ms, DAY_MS);
        assert_eq!(count, 365);
    }

    #[test]
    fn buckets_pick_minute_hour_or_day_from_the_range() {
        let start = 1_700_000_000_000;
        let minute = token_usage_buckets(Some(start), Some(start + 10 * MINUTE_MS), None);
        assert_eq!(minute.0, TokenUsageGranularity::Minute);
        assert_eq!(minute.1, MINUTE_MS);
        let hour = token_usage_buckets(Some(start), Some(start + 2 * HOUR_MS), None);
        assert_eq!(hour.0, TokenUsageGranularity::Hour);
        assert_eq!(hour.1, HOUR_MS);
        let day = token_usage_buckets(Some(start), Some(start + 90 * DAY_MS), None);
        assert_eq!(day.0, TokenUsageGranularity::Day);
        assert_eq!(day.1, DAY_MS);
    }

    #[test]
    fn explicit_bucket_ms_caps_at_1440_and_keeps_minute_granularity() {
        let start = 1_700_000_000_000;
        let (granularity, bucket_ms, _, count) =
            token_usage_buckets(Some(start), Some(start + 3 * DAY_MS), Some(MINUTE_MS));
        assert_eq!(granularity, TokenUsageGranularity::Minute);
        assert_eq!(bucket_ms, MINUTE_MS);
        assert_eq!(count, MAX_EXPLICIT_BUCKETS);
    }

    #[tokio::test]
    async fn empty_store_returns_zero_metrics_and_a_filled_year() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(overview.metrics, OverviewMetrics::default());
        assert_eq!(overview.token_usage_granularity, TokenUsageGranularity::Day);
        assert_eq!(overview.token_usage_series.len(), 365);
        assert!(
            overview
                .token_usage_series
                .iter()
                .all(|bucket| bucket.input_tokens == 0 && bucket.output_tokens == 0)
        );
    }

    #[tokio::test]
    async fn running_calls_are_omitted_from_counts_but_tokens_still_sum() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        store
            .start_llm_call(&sample("running", "gpt", "custom"))
            .await
            .unwrap();
        store
            .record_llm_usage(
                "running",
                Usage {
                    input_tokens: Some(10),
                    output_tokens: Some(4),
                    total_tokens: Some(14),
                    ..Usage::default()
                },
            )
            .await
            .unwrap();
        store
            .start_llm_call(&sample("done", "gpt", "custom"))
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "done",
            Usage {
                input_tokens: Some(20),
                output_tokens: Some(6),
                total_tokens: Some(26),
                ..Usage::default()
            },
            CallOutcome::completed("stop"),
        )
        .await;
        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(overview.metrics.llm_calls, 1);
        assert_eq!(overview.metrics.successful_calls, 1);
        assert_eq!(overview.metrics.failed_calls, 0);
        assert_eq!(overview.metrics.input_tokens, 30);
        assert_eq!(overview.metrics.output_tokens, 10);
        assert_eq!(overview.metrics.token_usage, 40);
    }

    #[tokio::test]
    async fn separates_error_cancelled_interrupted_and_running_counts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("calls.db");
        {
            let first = CallStore::at(path.clone());
            first
                .start_llm_call(&sample("interrupted", "gpt", "custom"))
                .await
                .unwrap();
        }
        let store = CallStore::at(path);
        store
            .start_llm_call(&sample("err", "gpt", "custom"))
            .await
            .unwrap();
        store
            .finish_llm_call(
                "err",
                CallOutcome::failed("provider", "nope").with_elapsed(4),
            )
            .await
            .unwrap();
        store
            .start_llm_call(&sample("cancel", "gpt", "custom"))
            .await
            .unwrap();
        store
            .finish_llm_call("cancel", CallOutcome::cancelled().with_elapsed(2))
            .await
            .unwrap();
        store
            .start_llm_call(&sample("active", "gpt", "custom"))
            .await
            .unwrap();
        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(overview.metrics.llm_calls, 3);
        assert_eq!(overview.metrics.successful_calls, 0);
        assert_eq!(overview.metrics.failed_calls, 1);
        assert_eq!(overview.metrics.cancelled_calls, 1);
        assert_eq!(overview.metrics.interrupted_calls, 1);
        assert_eq!(overview.metrics.running_calls, 1);
    }

    #[tokio::test]
    async fn partial_usage_sums_known_tokens_and_counts_unmeasured_calls() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let start = 1_699_999_200_000;
        let next = start + MINUTE_MS;
        let prompt = Usage::new(Some(12), None, None).with_cache_read(Some(5));
        for (id, at, usage) in [
            ("prompt", start, prompt),
            ("write", next, Usage::default().with_cache_write(Some(3))),
            ("output", next, Usage::new(None, Some(4), None)),
        ] {
            store
                .start_llm_call(&sample(id, "gpt", "custom"))
                .await
                .unwrap();
            store.rewrite_created_at(id, at).await.unwrap();
            finish_with_usage(&store, id, usage, CallOutcome::completed("stop")).await;
        }
        store
            .start_llm_call(&sample("missing", "gpt", "custom"))
            .await
            .unwrap();
        store.rewrite_created_at("missing", start).await.unwrap();
        store
            .finish_llm_call("missing", CallOutcome::failed("provider", "timeout"))
            .await
            .unwrap();

        let overview = store
            .overview(Some(start), Some(next + MINUTE_MS), &[], None)
            .await;
        assert_eq!(
            overview.metrics,
            OverviewMetrics {
                llm_calls: 4,
                successful_calls: 3,
                failed_calls: 1,
                input_tokens: 7,
                cache_read_tokens: 5,
                cache_write_tokens: 3,
                prompt_tokens: 15,
                output_tokens: 4,
                token_usage: 19,
                ..OverviewMetrics::default()
            }
        );
        assert_eq!(
            overview.token_usage_series,
            [
                TokenUsageBucket {
                    bucket_start_ms: start,
                    input_tokens: 7,
                    cache_read_tokens: 5,
                    ..TokenUsageBucket::default()
                },
                TokenUsageBucket {
                    bucket_start_ms: next,
                    cache_write_tokens: 3,
                    output_tokens: 4,
                    ..TokenUsageBucket::default()
                },
            ]
        );
    }

    #[tokio::test]
    async fn mixed_providers_count_selected_usage_and_only_recorded_costs() {
        use crate::providers::ModelPrice;

        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let start = 1_699_999_200_000;
        let price = ModelPrice {
            cache_read: 1.0,
            ..ModelPrice::default()
        };
        // Both protocols arrive as "custom". Chat includes cache in input, Messages excludes it.
        let fully_cached = |tokens| {
            Usage::new(Some(tokens), Some(2), Some(tokens + 2)).with_cache_read(Some(tokens))
        };
        let exclusive = Usage::new(Some(40), Some(3), Some(58))
            .with_context_input(Some(55))
            .with_cache_read(Some(10))
            .with_cache_write(Some(5));
        for (id, provider, usage, snapshot) in [
            ("paid", "chat", fully_cached(125_000), Some(&price)),
            ("unpriced", "messages", exclusive, None),
            ("other", "third", fully_cached(250_000), Some(&price)),
            (
                "model-test-probe",
                "chat",
                fully_cached(500_000),
                Some(&price),
            ),
        ] {
            let mut call = sample(id, "shared", "custom");
            call.model_hash = format!("custom:{provider}/shared");
            call.provider_url = format!("custom://{provider}");
            call.request_url.clone_from(&call.provider_url);
            store.start_llm_call(&call).await.unwrap();
            store.rewrite_created_at(id, start).await.unwrap();
            let cost = snapshot.and_then(|price| price.cost_usd_for_usage(&usage, "custom", None));
            store
                .record_llm_usage_with_cost(id, usage, cost, snapshot)
                .await
                .unwrap();
            store
                .finish_llm_call(id, CallOutcome::completed("stop"))
                .await
                .unwrap();
        }

        let models = ["custom:chat/shared".into(), "custom:messages/shared".into()];
        let overview = store
            .overview(Some(start), Some(start + MINUTE_MS), &models, None)
            .await;
        assert_eq!(
            overview.metrics,
            OverviewMetrics {
                llm_calls: 2,
                successful_calls: 2,
                input_tokens: 40,
                cache_read_tokens: 125_010,
                cache_write_tokens: 5,
                prompt_tokens: 125_055,
                output_tokens: 5,
                token_usage: 125_060,
                estimated_cost_usd: Some(0.125),
                ..OverviewMetrics::default()
            }
        );
        assert_eq!(
            overview.token_usage_series,
            [TokenUsageBucket {
                bucket_start_ms: start,
                input_tokens: 40,
                cache_read_tokens: 125_010,
                cache_write_tokens: 5,
                output_tokens: 5,
            }]
        );
    }

    #[tokio::test]
    async fn openai_style_input_subtracts_cache_anthropic_does_not() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        store
            .start_llm_call(&sample("openai", "gpt", "custom"))
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "openai",
            Usage {
                input_tokens: Some(60),
                output_tokens: Some(5),
                cache_read_tokens: Some(20),
                cache_write_tokens: Some(30),
                total_tokens: Some(65),
                ..Usage::default()
            },
            CallOutcome::completed("stop"),
        )
        .await;
        store
            .start_llm_call(&sample("claude", "claude", "custom"))
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "claude",
            Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cache_read_tokens: Some(20),
                cache_write_tokens: Some(30),
                total_tokens: Some(65),
                ..Usage::default()
            },
            CallOutcome::completed("stop"),
        )
        .await;
        let openai = store
            .overview(None, None, &["custom:test-provider/gpt".into()], None)
            .await;
        assert_eq!(openai.metrics.input_tokens, 10);
        assert_eq!(openai.metrics.prompt_tokens, 60);
        let claude = store
            .overview(None, None, &["custom:test-provider/claude".into()], None)
            .await;
        assert_eq!(claude.metrics.input_tokens, 10);
        assert_eq!(claude.metrics.prompt_tokens, 60);
    }

    #[tokio::test]
    async fn anthropic_request_type_keeps_exclusive_input() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        store
            .start_llm_call(&sample("native", "claude", "anthropic"))
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "native",
            Usage {
                input_tokens: Some(40),
                output_tokens: Some(2),
                cache_read_tokens: Some(5),
                cache_write_tokens: Some(5),
                total_tokens: Some(42),
                ..Usage::default()
            },
            CallOutcome::completed("stop"),
        )
        .await;
        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(overview.metrics.input_tokens, 40);
        assert_eq!(overview.metrics.prompt_tokens, 50);
    }

    #[tokio::test]
    async fn range_fills_empty_buckets_and_filters_by_time() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let start = 1_699_999_200_000_i64;
        store
            .start_llm_call(&sample("inside", "gpt", "custom"))
            .await
            .unwrap();
        store
            .rewrite_created_at("inside", start + HOUR_MS)
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "inside",
            Usage {
                input_tokens: Some(8),
                output_tokens: Some(2),
                total_tokens: Some(10),
                ..Usage::default()
            },
            CallOutcome::completed("stop"),
        )
        .await;
        store
            .start_llm_call(&sample("outside", "gpt", "custom"))
            .await
            .unwrap();
        store
            .rewrite_created_at("outside", start + 10 * HOUR_MS)
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "outside",
            Usage {
                input_tokens: Some(99),
                output_tokens: Some(99),
                total_tokens: Some(198),
                ..Usage::default()
            },
            CallOutcome::completed("stop"),
        )
        .await;
        let overview = store
            .overview(Some(start), Some(start + 3 * HOUR_MS), &[], None)
            .await;
        assert_eq!(
            overview.token_usage_granularity,
            TokenUsageGranularity::Hour
        );
        assert_eq!(overview.token_usage_series.len(), 3);
        assert_eq!(overview.metrics.llm_calls, 1);
        assert_eq!(overview.metrics.input_tokens, 8);
        let total_in_series: i64 = overview
            .token_usage_series
            .iter()
            .map(|bucket| bucket.input_tokens + bucket.output_tokens)
            .sum();
        assert_eq!(total_in_series, 10);
        assert!(
            overview
                .token_usage_series
                .iter()
                .any(|bucket| bucket.input_tokens == 0)
        );
    }

    #[tokio::test]
    async fn aggregates_snapshotted_costs_and_ignores_unpriced_null_rows() {
        use crate::providers::{ModelPrice, ModelPriceTier};

        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let price = ModelPrice {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
            cache_write_1h: Some(6.0),
            tiers: vec![ModelPriceTier {
                above: 200_000,
                input: 6.0,
                output: 22.5,
                cache_read: 0.6,
                cache_write: 7.5,
            }],
        };

        // Call 1: base tier with 5m + 1h cache write tokens.
        store
            .start_llm_call(&sample("priced-base", "claude", "anthropic"))
            .await
            .unwrap();
        let usage_base = Usage::new(Some(10_000), Some(2_000), Some(62_000))
            .with_context_input(Some(60_000))
            .with_cache_read(Some(20_000))
            .with_cache_write(Some(30_000));
        // 10k fresh @ $3 ($0.03) + 2k out @ $15 ($0.03) + 20k read @ $0.3 ($0.006)
        // + 10k 5m write @ $3.75 ($0.0375) + 20k 1h write @ $6 ($0.12) = $0.2235.
        let cost_base = price
            .cost_usd_for_usage(&usage_base, "anthropic", Some(20_000))
            .unwrap();
        assert!((cost_base - 0.2235).abs() < 1e-9, "cost_base={cost_base}");
        store
            .record_llm_usage_with_cost("priced-base", usage_base, Some(cost_base), Some(&price))
            .await
            .unwrap();
        store
            .finish_llm_call("priced-base", CallOutcome::completed("stop"))
            .await
            .unwrap();

        // Call 2: long-context tier triggered by fresh_input + cache_read >= 200k.
        store
            .start_llm_call(&sample("priced-long", "claude", "anthropic"))
            .await
            .unwrap();
        let usage_long = Usage::new(Some(50_000), Some(1_000), Some(251_000))
            .with_context_input(Some(250_000))
            .with_cache_read(Some(200_000));
        // 50k @ $6 ($0.30) + 1k @ $22.5 ($0.0225) + 200k @ $0.6 ($0.12) = $0.4425.
        let cost_long = price
            .cost_usd_for_usage(&usage_long, "anthropic", None)
            .unwrap();
        assert!((cost_long - 0.4425).abs() < 1e-9, "cost_long={cost_long}");
        store
            .record_llm_usage_with_cost("priced-long", usage_long, Some(cost_long), Some(&price))
            .await
            .unwrap();
        store
            .finish_llm_call("priced-long", CallOutcome::completed("stop"))
            .await
            .unwrap();

        // Call 3: unpriced model (NULL estimated_cost_usd) must not poison SUM.
        store
            .start_llm_call(&sample("unpriced", "local-llm", "custom"))
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "unpriced",
            Usage::new(Some(100), Some(50), Some(150)),
            CallOutcome::completed("stop"),
        )
        .await;

        let all = store.overview(None, None, &[], None).await;
        let all_cost = all
            .metrics
            .estimated_cost_usd
            .expect("priced calls must produce Some cost");
        assert!(
            (all_cost - 0.666).abs() < 1e-9,
            "expected $0.666, got {all_cost}"
        );
        let unpriced_only = store
            .overview(None, None, &["custom:test-provider/local-llm".into()], None)
            .await;
        assert_eq!(
            unpriced_only.metrics.estimated_cost_usd, None,
            "unpriced model must aggregate to None"
        );
    }

    #[tokio::test]
    async fn explicitly_zero_priced_calls_return_some_zero_unlike_unpriced_none() {
        use crate::providers::ModelPrice;

        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        store
            .start_llm_call(&sample("free-priced", "free-llm", "custom"))
            .await
            .unwrap();
        let free_price = ModelPrice::default();
        store
            .record_llm_usage_with_cost(
                "free-priced",
                Usage::new(Some(100), Some(50), Some(150)),
                Some(0.0),
                Some(&free_price),
            )
            .await
            .unwrap();
        store
            .finish_llm_call("free-priced", CallOutcome::completed("stop"))
            .await
            .unwrap();

        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(
            overview.metrics.estimated_cost_usd,
            Some(0.0),
            "explicitly $0-priced model must aggregate to Some(0.0)"
        );
    }

    #[tokio::test]
    async fn anthropic_custom_call_with_context_input_tokens_is_not_double_subtracted() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        store
            .start_llm_call(&sample("anthropic-custom", "claude-sonnet-4-5", "custom"))
            .await
            .unwrap();
        // Anthropic records request_type="custom" with cache-exclusive input_tokens=50000
        // and context_input_tokens=65000, where fresh_input >= cache_read + cache_write.
        finish_with_usage(
            &store,
            "anthropic-custom",
            Usage::new(Some(50_000), Some(2_000), Some(67_000))
                .with_context_input(Some(65_000))
                .with_cache_read(Some(10_000))
                .with_cache_write(Some(5_000)),
            CallOutcome::completed("stop"),
        )
        .await;

        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(
            overview.metrics.input_tokens, 50_000,
            "Anthropic exclusive input_tokens must not be double-subtracted"
        );
        assert_eq!(overview.metrics.cache_read_tokens, 10_000);
        assert_eq!(overview.metrics.cache_write_tokens, 5_000);
        assert_eq!(overview.metrics.prompt_tokens, 65_000);
        assert_eq!(overview.metrics.output_tokens, 2_000);
        let series_input: i64 = overview
            .token_usage_series
            .iter()
            .map(|bucket| bucket.input_tokens)
            .sum();
        assert_eq!(series_input, 50_000);
    }

    #[tokio::test]
    async fn overview_excludes_model_test_probes() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));

        store
            .start_llm_call(&sample("real-call", "gpt-5", "openai-chat"))
            .await
            .unwrap();
        finish_with_usage(
            &store,
            "real-call",
            Usage::new(Some(120), Some(30), Some(150)),
            CallOutcome::completed("stop"),
        )
        .await;

        let mut test_call = sample("model-test-1234", "gpt-5", "openai-chat");
        test_call.run_id = "model-test".into();
        store.start_llm_call(&test_call).await.unwrap();
        store
            .finish_llm_call(
                "model-test-1234",
                CallOutcome::failed("provider", "HTTP 401"),
            )
            .await
            .unwrap();

        let mut official_call =
            sample("cursor:req-official", "claude-4.5-sonnet", "cursor-run-sse");
        official_call.run_id = "cursor-official".into();
        official_call.provider_type = "cursor".into();
        official_call.model_hash = String::new();
        store.start_llm_call(&official_call).await.unwrap();
        store
            .finish_llm_call("cursor:req-official", CallOutcome::completed("stop"))
            .await
            .unwrap();

        let mut cursor_provider_call = sample(
            "legacy-cursor-only",
            "claude-4.5-sonnet",
            "cursor-agent-sse",
        );
        cursor_provider_call.run_id = "other-run".into();
        cursor_provider_call.provider_type = "cursor".into();
        cursor_provider_call.model_hash = String::new();
        store.start_llm_call(&cursor_provider_call).await.unwrap();
        store
            .finish_llm_call("legacy-cursor-only", CallOutcome::completed("stop"))
            .await
            .unwrap();

        let overview = store.overview(None, None, &[], None).await;
        assert_eq!(overview.metrics.llm_calls, 1);
        assert_eq!(overview.metrics.successful_calls, 1);
        assert_eq!(overview.metrics.failed_calls, 0);
        assert_eq!(overview.metrics.input_tokens, 120);
        assert_eq!(overview.metrics.output_tokens, 30);
    }
}
