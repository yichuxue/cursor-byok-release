//! Provides aggregate data for the control API.
//! Efficient database aggregates for the desktop overview.

use std::time::Duration;

use sqlx::{sqlite::SqliteRow, Connection, Row, SqliteConnection};
use time::OffsetDateTime;
use tokio::time::{timeout_at, Instant};

use crate::{
    model::{Overview, OverviewMetrics, TokenUsageBucket, TokenUsageGranularity, UsageDay},
    Result,
};

use super::{call_page::OFFICIAL_TRACES, deadline::TimedConnection, Store};

mod calendar;
#[cfg(test)]
mod cancellation;

const OVERVIEW_DAYS: u64 = 365;
const OVERVIEW_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_TREND_BUCKETS: i64 = 1440;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

const OUTPUT_TOKENS: &str = "CASE WHEN output_tokens >= 0 THEN output_tokens END";
pub(super) const TOTAL_TOKENS: &str = "CASE WHEN total_tokens >= 0 THEN total_tokens END";
pub(super) const CACHE_READ_TOKENS: &str =
    "CASE WHEN cache_read_tokens >= 0 AND (input_tokens IS NULL OR fresh_input_tokens IS NOT NULL)
          THEN cache_read_tokens END";
pub(super) const CACHE_WRITE_TOKENS: &str =
    "CASE WHEN cache_write_tokens >= 0 AND (input_tokens IS NULL OR fresh_input_tokens IS NOT NULL)
          THEN cache_write_tokens END";
const CACHE_HIT: &str = "fresh_input_tokens IS NOT NULL AND cache_read_tokens IS NOT NULL";

fn usage_index(filtered: bool) -> &'static str {
    if filtered {
        "llm_calls_calendar_model"
    } else {
        "llm_calls_calendar_created"
    }
}

fn model_filter(filtered: bool) -> &'static str {
    if filtered {
        "AND model_hash IS NOT NULL AND model_hash IN (SELECT value FROM json_each(?3))"
    } else {
        ""
    }
}

fn saturating_token_sum(column: &str) -> String {
    const RADIX: i64 = 1 << (i64::BITS - 1 - f64::MANTISSA_DIGITS);
    format!(
        "CAST(CAST(TOTAL({column} / {RADIX}) AS INTEGER) * {RADIX}
              + COALESCE(SUM({column} % {RADIX}), 0) AS INTEGER)"
    )
}

fn overview_query(filtered: bool) -> String {
    let index = usage_index(filtered);
    let models = model_filter(filtered);
    let priced = "input_per_million IS NOT NULL AND output_tokens >= 0";
    let sources = format!(
        "WITH calls AS (
                SELECT status, fresh_input_tokens,
                       {OUTPUT_TOKENS} AS output_tokens,
                       accounted_tokens, has_measured_tokens, incomplete_total,
                       {CACHE_READ_TOKENS} AS cache_read_tokens,
                       {CACHE_WRITE_TOKENS} AS cache_write_tokens,
                       CASE WHEN {priced} THEN estimated_cost_usd END AS estimated_cost_usd,
                       CASE WHEN {priced} THEN estimated_cache_cost_usd END AS estimated_cache_cost_usd,
                       CASE WHEN {priced} THEN estimated_saved_cost_usd END AS estimated_saved_cost_usd
                FROM llm_calls INDEXED BY {index}
                WHERE created_at_ms BETWEEN ?1 AND ?2 {models}
                UNION ALL
                SELECT status, NULL, NULL, 0, 0, 1, NULL, NULL, NULL, NULL, NULL
                {OFFICIAL_TRACES}
                  AND ?3 IS NULL
                  AND received_at_ms BETWEEN ?1 AND ?2
             )"
    );
    let reuse = format!("{CACHE_HIT} AND cache_write_tokens IS NOT NULL");
    let partial = "fresh_input_tokens IS NULL OR output_tokens IS NULL";
    format!(
        "{sources}
         SELECT COUNT(*) AS llm_calls,
             COUNT(*) FILTER (WHERE {partial}) AS unknown_usage_calls,
             SUM(incomplete_total) AS unknown_total_calls,
             SUM(has_measured_tokens) AS measured_calls,
             COUNT(fresh_input_tokens) AS input_calls,
             COUNT(cache_read_tokens) AS cache_read_calls,
             COUNT(cache_write_tokens) AS cache_write_calls,
             COUNT(output_tokens) AS output_calls,
             {token_usage} AS token_usage,
             {input} AS input_tokens,
             {cache_read} AS cache_read_tokens,
             {cache_write} AS cache_write_tokens,
             {output} AS output_tokens,
             COUNT(*) FILTER (WHERE status = 'completed') AS successful_calls,
             COUNT(*) FILTER (WHERE status = 'error') AS failed_calls,
             COUNT(*) FILTER (WHERE status = 'cancelled') AS cancelled_calls,
             COUNT(*) FILTER (WHERE status = 'interrupted') AS interrupted_calls,
             COUNT(*) FILTER (WHERE status = 'running') AS running_calls,
             COUNT(*) FILTER (WHERE estimated_cost_usd IS NULL) AS unknown_cost_calls,
             COUNT(*) FILTER (WHERE {CACHE_HIT}) AS cache_hit_calls,
             TOTAL(cache_read_tokens) FILTER (WHERE {CACHE_HIT}) AS hit_reads,
             TOTAL(fresh_input_tokens + cache_read_tokens) FILTER (WHERE {CACHE_HIT}) AS hit_total,
             COUNT(*) FILTER (WHERE {reuse}) AS cache_reuse_calls,
             TOTAL(cache_read_tokens) FILTER (WHERE {reuse}) AS reuse_reads,
             TOTAL(fresh_input_tokens + cache_read_tokens + cache_write_tokens)
                 FILTER (WHERE {reuse}) AS reuse_total,
             TOTAL(estimated_cost_usd) AS estimated_cost_usd,
             TOTAL(estimated_cache_cost_usd) AS estimated_cache_cost_usd,
             TOTAL(estimated_saved_cost_usd) AS estimated_saved_cost_usd
         FROM calls HAVING COUNT(*) > 0",
        token_usage = saturating_token_sum("accounted_tokens"),
        input = saturating_token_sum("fresh_input_tokens"),
        cache_read = saturating_token_sum("cache_read_tokens"),
        cache_write = saturating_token_sum("cache_write_tokens"),
        output = saturating_token_sum("output_tokens"),
    )
}

fn overview_ranges(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    first_bucket: i64,
    bucket_count: i64,
    bucket_ms: i64,
) -> impl Iterator<Item = (Option<usize>, i64, i64)> {
    let start = i128::from(start_ms.unwrap_or(i64::MIN));
    let end = end_ms.map_or(i128::from(i64::MAX) + 1, i128::from);
    let boundary = move |offset| i128::from(first_bucket + offset) * i128::from(bucket_ms);
    (-1..=bucket_count).filter_map(move |offset| {
        let lower = if offset < 0 {
            start
        } else {
            start.max(boundary(offset))
        };
        let upper = if offset == bucket_count {
            end
        } else {
            end.min(boundary(offset + 1))
        };
        if lower >= upper {
            return None;
        }
        let index = (0..bucket_count)
            .contains(&offset)
            .then_some(offset as usize);
        Some((index, lower as i64, (upper - 1) as i64))
    })
}

impl Store {
    pub async fn overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
    ) -> Result<Overview> {
        let (overview, _) = self
            .query_overview(start_ms, end_ms, model_hashes, bucket_ms, None)
            .await?;
        Ok(overview)
    }

    pub(crate) async fn overview_with_calendar(
        &self,
        start_ms: i64,
        end_ms: i64,
        model_hashes: Option<&str>,
        calendar_end: i64,
    ) -> Result<(Overview, Vec<UsageDay>)> {
        self.query_overview(
            Some(start_ms),
            Some(end_ms),
            model_hashes,
            None,
            Some(calendar_end),
        )
        .await
    }

    async fn query_overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
        calendar_end: Option<i64>,
    ) -> Result<(Overview, Vec<UsageDay>)> {
        let deadline = Instant::now() + OVERVIEW_TIMEOUT;
        let query = async {
            let mut connection = TimedConnection::acquire(&self.pool, deadline.into_std()).await?;
            let result = Self::overview_snapshot(
                connection.connection(),
                start_ms,
                end_ms,
                model_hashes,
                bucket_ms,
                calendar_end,
            )
            .await;
            connection.release().await?;
            result
        };
        match timeout_at(deadline, query).await {
            Ok(result) if Instant::now() < deadline => result,
            _ => Err(crate::Error::Store("overview timed out".into())),
        }
    }

    async fn overview_snapshot(
        connection: &mut SqliteConnection,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
        calendar_end: Option<i64>,
    ) -> Result<(Overview, Vec<UsageDay>)> {
        let mut transaction = connection.begin().await?;
        let overview =
            Self::read_overview(&mut transaction, start_ms, end_ms, model_hashes, bucket_ms)
                .await?;
        let calendar = match calendar_end {
            Some(end) => calendar::read(&mut transaction, end, model_hashes).await?,
            None => Vec::new(),
        };
        transaction.commit().await?;
        Ok((overview, calendar))
    }

    async fn read_overview(
        connection: &mut SqliteConnection,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
    ) -> Result<Overview> {
        let (token_usage_granularity, bucket_ms, first_bucket, bucket_count) =
            token_usage_buckets(start_ms, end_ms, bucket_ms);
        let mut token_usage_series = (0..bucket_count)
            .map(|offset| TokenUsageBucket {
                bucket_start_ms: (first_bucket + offset).saturating_mul(bucket_ms),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let query = overview_query(model_hashes.is_some());
        let ranges = overview_ranges(start_ms, end_ms, first_bucket, bucket_count, bucket_ms);
        let mut metrics = OverviewMetrics::default();
        let (mut hit_reads, mut hit_total) = (0.0, 0.0);
        let (mut reuse_reads, mut reuse_total) = (0.0, 0.0);
        for (index, lower, upper) in ranges {
            let Some(row) = sqlx::query(&query)
                .bind(lower)
                .bind(upper)
                .bind(model_hashes)
                .fetch_optional(&mut *connection)
                .await?
            else {
                continue;
            };
            let bucket = read_bucket(&row)?;
            metrics.llm_calls += bucket.llm_calls;
            metrics.unknown_usage_calls += bucket.unknown_usage_calls;
            metrics.unknown_total_calls += bucket.unknown_total_calls;
            metrics.measured_calls += bucket.measured_calls;
            metrics.input_calls += bucket.input_calls;
            metrics.cache_read_calls += bucket.cache_read_calls;
            metrics.cache_write_calls += bucket.cache_write_calls;
            metrics.output_calls += bucket.output_calls;
            metrics.token_usage = metrics.token_usage.saturating_add(bucket.token_usage);
            metrics.input_tokens = metrics.input_tokens.saturating_add(bucket.input_tokens);
            metrics.output_tokens = metrics.output_tokens.saturating_add(bucket.output_tokens);
            metrics.cache_read_tokens = metrics
                .cache_read_tokens
                .saturating_add(bucket.cache_read_tokens);
            metrics.cache_write_tokens = metrics
                .cache_write_tokens
                .saturating_add(bucket.cache_write_tokens);
            metrics.successful_calls += row.try_get::<i64, _>("successful_calls")?;
            metrics.failed_calls += row.try_get::<i64, _>("failed_calls")?;
            metrics.cancelled_calls += row.try_get::<i64, _>("cancelled_calls")?;
            metrics.interrupted_calls += row.try_get::<i64, _>("interrupted_calls")?;
            metrics.running_calls += row.try_get::<i64, _>("running_calls")?;
            metrics.unknown_cost_calls += row.try_get::<i64, _>("unknown_cost_calls")?;
            metrics.cache_hit_calls += row.try_get::<i64, _>("cache_hit_calls")?;
            metrics.cache_reuse_calls += row.try_get::<i64, _>("cache_reuse_calls")?;
            metrics.estimated_cost_usd += row.try_get::<f64, _>("estimated_cost_usd")?;
            metrics.estimated_cache_cost_usd +=
                row.try_get::<f64, _>("estimated_cache_cost_usd")?;
            metrics.estimated_saved_cost_usd +=
                row.try_get::<f64, _>("estimated_saved_cost_usd")?;
            hit_reads += row.try_get::<f64, _>("hit_reads")?;
            hit_total += row.try_get::<f64, _>("hit_total")?;
            reuse_reads += row.try_get::<f64, _>("reuse_reads")?;
            reuse_total += row.try_get::<f64, _>("reuse_total")?;
            if let Some(index) = index {
                let target = &mut token_usage_series[index];
                *target = TokenUsageBucket {
                    bucket_start_ms: target.bucket_start_ms,
                    ..bucket
                };
            }
        }
        metrics.prompt_tokens = saturating_sum(&[
            metrics.input_tokens,
            metrics.cache_read_tokens,
            metrics.cache_write_tokens,
        ]);
        metrics.cache_hit_rate = (hit_total > 0.0).then(|| hit_reads / hit_total);
        metrics.cache_reuse_rate = (reuse_total > 0.0).then(|| reuse_reads / reuse_total);

        Ok(Overview {
            metrics,
            token_usage_granularity,
            token_usage_series,
        })
    }
}

fn read_bucket(row: &SqliteRow) -> Result<TokenUsageBucket> {
    Ok(TokenUsageBucket {
        bucket_start_ms: 0,
        llm_calls: row.try_get("llm_calls")?,
        unknown_usage_calls: row.try_get("unknown_usage_calls")?,
        unknown_total_calls: row.try_get("unknown_total_calls")?,
        measured_calls: row.try_get("measured_calls")?,
        input_calls: row.try_get("input_calls")?,
        cache_read_calls: row.try_get("cache_read_calls")?,
        cache_write_calls: row.try_get("cache_write_calls")?,
        output_calls: row.try_get("output_calls")?,
        token_usage: non_negative(row.try_get("token_usage")?),
        input_tokens: non_negative(row.try_get("input_tokens")?),
        cache_read_tokens: non_negative(row.try_get("cache_read_tokens")?),
        cache_write_tokens: non_negative(row.try_get("cache_write_tokens")?),
        output_tokens: non_negative(row.try_get("output_tokens")?),
    })
}

fn token_usage_buckets(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    requested_bucket_ms: Option<i64>,
) -> (TokenUsageGranularity, i64, i64, i64) {
    if let (Some(start_ms), Some(end_ms)) = (start_ms, end_ms) {
        let duration_ms = end_ms.saturating_sub(start_ms).max(1);
        let default_bucket_ms = if duration_ms <= HOUR_MS {
            MINUTE_MS
        } else if duration_ms <= 60 * HOUR_MS {
            HOUR_MS
        } else {
            DAY_MS
        };
        let bucket_ms = requested_bucket_ms
            .filter(|bucket_ms| *bucket_ms >= MINUTE_MS)
            .unwrap_or(default_bucket_ms);
        let granularity = if bucket_ms < HOUR_MS {
            TokenUsageGranularity::Minute
        } else if bucket_ms < DAY_MS {
            TokenUsageGranularity::Hour
        } else {
            TokenUsageGranularity::Day
        };
        let last_bucket = end_ms.saturating_sub(1).div_euclid(bucket_ms);
        let first_bucket = start_ms.div_euclid(bucket_ms);
        let bucket_count = (last_bucket - first_bucket + 1).clamp(1, MAX_TREND_BUCKETS);
        return (
            granularity,
            bucket_ms,
            last_bucket - bucket_count + 1,
            bucket_count,
        );
    }

    let now_ms = OffsetDateTime::now_utc()
        .unix_timestamp_nanos()
        .div_euclid(1_000_000) as i64;
    let today = now_ms.div_euclid(DAY_MS);
    (
        TokenUsageGranularity::Day,
        DAY_MS,
        today - OVERVIEW_DAYS as i64 + 1,
        OVERVIEW_DAYS as i64,
    )
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

fn saturating_sum(values: &[i64]) -> i64 {
    values
        .iter()
        .fold(0_i64, |total, value| total.saturating_add(*value))
}

#[cfg(test)]
mod tests {
    use super::{Store, DAY_MS, HOUR_MS, MINUTE_MS};
    use sqlx::Row;

    #[tokio::test]
    async fn open_bounds_include_extremes_without_repeating_or_inventing_calls() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms) VALUES
                ('first', 'cursor_official', 'completed', ?1),
                ('last', 'cursor_official', 'cancelled', ?2)",
        )
        .bind(i64::MIN)
        .bind(i64::MAX)
        .execute(store.pool())
        .await
        .unwrap();
        for (start, end, completed, cancelled) in [
            (None, None, 1, 1),
            (None, Some(i64::MIN), 0, 0),
            (None, Some(i64::MIN + 1), 1, 0),
            (None, Some(i64::MAX), 1, 0),
            (Some(i64::MAX), None, 0, 1),
            (Some(i64::MAX), Some(i64::MAX), 0, 0),
            (Some(i64::MAX), Some(i64::MIN), 0, 0),
        ] {
            let result = store.overview(start, end, None, None).await.unwrap();
            assert_eq!(result.metrics.llm_calls, completed + cancelled);
            assert_eq!(result.metrics.successful_calls, completed);
            assert_eq!(result.metrics.cancelled_calls, cancelled);
            assert!(result
                .token_usage_series
                .iter()
                .all(|row| row.llm_calls == 0));
        }
        store.close().await;
    }

    #[tokio::test]
    async fn extreme_timestamps_keep_trends_bounded() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        for (start, end, count) in [
            (i64::MIN, i64::MIN + 1, 1),
            (i64::MIN, i64::MAX, 1440),
            (i64::MAX - 1, i64::MAX, 1),
        ] {
            let (overview, calendar) = store
                .overview_with_calendar(start, end, None, i64::MAX)
                .await
                .unwrap();
            assert_eq!(overview.token_usage_series.len(), count);
            assert_eq!(calendar.last().unwrap().start_ms, i64::MAX - DAY_MS);
        }
        store.close().await;
    }

    #[tokio::test]
    async fn clipped_and_oversized_buckets_keep_calls_on_their_utc_boundary() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let earliest_minute = (i64::MIN / MINUTE_MS) * MINUTE_MS;
        sqlx::query(
            "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms) VALUES
                ('first', 'cursor_official', 'completed', ?1),
                ('next', 'cursor_official', 'completed', ?1 + 1),
                ('minute', 'cursor_official', 'completed', ?2),
                ('epoch', 'cursor_official', 'completed', 0)",
        )
        .bind(i64::MIN)
        .bind(earliest_minute)
        .execute(store.pool())
        .await
        .unwrap();
        for (start, end, width, expected) in [
            (-1, 1, i64::MAX, vec![(-i64::MAX, 0), (0, 1)]),
            (
                i64::MIN,
                earliest_minute + 1,
                MINUTE_MS,
                vec![(i64::MIN, 2), (earliest_minute, 1)],
            ),
            (
                i64::MIN,
                1,
                i64::MAX,
                vec![(i64::MIN, 1), (-i64::MAX, 2), (0, 1)],
            ),
        ] {
            let result = store
                .overview(Some(start), Some(end), None, Some(width))
                .await
                .unwrap();
            let series: Vec<_> = result
                .token_usage_series
                .iter()
                .map(|bucket| (bucket.bucket_start_ms, bucket.llm_calls))
                .collect();
            assert_eq!(series, expected);
            assert_eq!(
                result.metrics.llm_calls,
                series.iter().map(|(_, calls)| calls).sum::<i64>()
            );
        }
        store.close().await;
    }

    #[tokio::test]
    async fn bounded_overviews_seek_by_model_or_time_for_each_source() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        for (filter, index, expected) in [
            (
                None,
                "llm_calls_calendar_created",
                "(created_at_ms>? AND created_at_ms<?)",
            ),
            (
                Some(r#"["selected"]"#),
                "llm_calls_calendar_model",
                "(model_hash=? AND created_at_ms>? AND created_at_ms<?)",
            ),
        ] {
            let query = super::overview_query(filter.is_some());
            let plan = sqlx::query(&format!("EXPLAIN QUERY PLAN {query}"))
                .bind(0_i64)
                .bind(MINUTE_MS)
                .bind(filter)
                .fetch_all(store.pool())
                .await
                .unwrap();
            let details = plan
                .iter()
                .map(|row| row.get::<&str, _>("detail"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !details.contains("USE TEMP B-TREE FOR GROUP BY"),
                "{details}"
            );
            assert!(
                details.lines().any(|step| {
                    step.starts_with("SEARCH llm_calls USING ")
                        && step.contains(index)
                        && step.contains(expected)
                }),
                "{details}"
            );
            if filter.is_none() {
                assert!(
                    details.contains("received_at_ms>?") && details.contains("received_at_ms<?"),
                    "{details}"
                );
            }
        }
        store.close().await;
    }

    #[tokio::test]
    async fn clipped_trends_keep_earlier_totals_and_weight_cache_rates_across_buckets() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "WITH samples(at_ms, state, input, reads, writes, output) AS (VALUES
                (1, 'completed', 1, 9, 10, 1),
                (60000, 'cancelled', 90, 0, 0, 4),
                (86400000, 'error', 0, 0, NULL, NULL)
             ) INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, model_hash,
                provider_type, provider_url, request_type, request_url, model_id,
                display_name, status, created_at_ms, message_count, tool_count, detailed,
                input_tokens, cache_read_tokens, cache_write_tokens, output_tokens,
                input_per_million, output_per_million, cache_read_per_million, cache_write_per_million
             ) SELECT at_ms, 'run', 'session', at_ms, 'selected', 'anthropic', '', 'anthropic', '',
                      'model', 'model', state, at_ms, 1, 0, 0, input, reads, writes, output,
                      1000000, 1000000, 1000000, 1000000 FROM samples;
             INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
             VALUES ('official', 'cursor_official', 'completed', 60001);",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let result = store
            .overview(Some(0), Some(DAY_MS + 1), None, Some(MINUTE_MS))
            .await
            .unwrap();
        let metrics = result.metrics;
        assert_eq!(metrics.llm_calls, 4);
        assert_eq!(metrics.successful_calls, 2);
        assert_eq!(metrics.cancelled_calls, 1);
        assert_eq!(metrics.failed_calls, 1);
        assert_eq!(metrics.cache_hit_rate, Some(9.0 / 100.0));
        assert_eq!(metrics.cache_reuse_rate, Some(9.0 / 110.0));
        assert_eq!(metrics.estimated_cost_usd, 115.0);
        assert_eq!(metrics.unknown_cost_calls, 2);
        assert_eq!(metrics.token_usage, 115);
        let series = result.token_usage_series;
        assert_eq!(series.len(), 1440);
        assert_eq!(series[0].bucket_start_ms, MINUTE_MS);
        assert_eq!(series[0].llm_calls, 2);
        assert_eq!(series[0].token_usage, 94);
        assert_eq!(series[1439].llm_calls, 1);
        assert_eq!(series[1439].unknown_total_calls, 1);
        let filter = Some(r#"["selected"]"#);
        for (start, end, expected) in [
            (None, Some(MINUTE_MS), 1),
            (Some(MINUTE_MS), None, 2),
            (None, None, 3),
            (Some(2), Some(20), 0),
        ] {
            let result = store.overview(start, end, filter, None).await.unwrap();
            assert_eq!(result.metrics.llm_calls, expected);
            assert!(result
                .token_usage_series
                .iter()
                .all(|row| row.llm_calls == 0));
        }
        store.close().await;
    }

    #[tokio::test]
    async fn usage_saturates_per_field_and_bucket_without_rounding_large_integers() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("overflow.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        let maximum = i64::MAX;
        let precise = (1_i64 << 53) + 1;
        sqlx::query(
            "WITH samples(at_ms, input, reads, writes, output, reported) AS (VALUES
                (1, ?1, ?1, ?1, ?1, ?1),
                (2, 1, 1, 1, 1, 1),
                (60000, ?2 - 2, ?2, ?1 - 2, 1, ?1 - 2),
                (60001, 2, 0, 1, 0, 1),
                (120000, ?1, 1, 2, 3, NULL),
                (180000, ?1, 1, 2, 3, 0),
                (180001, NULL, NULL, NULL, -1, -1),
                (240000, NULL, ?2, NULL, NULL, NULL)
             ) INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
                request_type, request_url, model_id, display_name, status, created_at_ms,
                message_count, tool_count, detailed, input_tokens, cache_read_tokens,
                cache_write_tokens, output_tokens, total_tokens
             ) SELECT at_ms, 'run', 'chat', at_ms, 'anthropic', '', 'anthropic', '', 'model',
                      'model', 'completed', at_ms, 1, 0, 0, input, reads, writes, output, reported
               FROM samples",
        )
        .bind(maximum)
        .bind(precise)
        .execute(store.pool())
        .await
        .unwrap();

        let (overview, calendar) = store
            .overview_with_calendar(0, 5 * MINUTE_MS, None, DAY_MS)
            .await
            .unwrap();
        let totals = overview.metrics;
        let day = calendar.last().unwrap();
        assert_eq!(day.total_tokens, maximum);
        assert_eq!(day.measured_calls, totals.measured_calls);
        assert_eq!(day.unknown_total_calls, totals.unknown_total_calls);
        assert_eq!(totals.llm_calls, 8);
        assert_eq!(totals.measured_calls, 7);
        assert_eq!(totals.unknown_total_calls, 2);
        assert_eq!(totals.unknown_usage_calls, 2);
        assert_eq!(totals.token_usage, maximum);
        assert_eq!(totals.prompt_tokens, maximum);
        assert_eq!(totals.input_tokens, maximum);
        assert_eq!(totals.cache_read_tokens, maximum);
        assert_eq!(totals.cache_write_tokens, maximum);
        assert_eq!(totals.output_tokens, maximum);

        let buckets = overview.token_usage_series;
        assert_eq!(buckets.len(), 5);
        for (bucket, expected) in buckets.iter().zip([
            [maximum; 5],
            [maximum - 1, precise, precise, maximum - 1, 1],
            [maximum, maximum, 1, 2, 3],
            [0, maximum, 1, 2, 3],
            [precise, 0, precise, 0, 0],
        ]) {
            assert_eq!(
                [
                    bucket.token_usage,
                    bucket.input_tokens,
                    bucket.cache_read_tokens,
                    bucket.cache_write_tokens,
                    bucket.output_tokens,
                ],
                expected
            );
            let start = bucket.bucket_start_ms;
            let isolated = store
                .overview(Some(start), Some(start + MINUTE_MS), None, None)
                .await
                .unwrap();
            assert_eq!(&isolated.token_usage_series[0], bucket);
            assert_eq!(isolated.metrics.token_usage, bucket.token_usage);
            assert_eq!(isolated.metrics.input_tokens, bucket.input_tokens);
            assert_eq!(isolated.metrics.cache_read_tokens, bucket.cache_read_tokens);
            assert_eq!(
                isolated.metrics.cache_write_tokens,
                bucket.cache_write_tokens
            );
            assert_eq!(isolated.metrics.output_tokens, bucket.output_tokens);
        }
        store.close().await;
    }

    #[tokio::test]
    async fn reported_totals_and_component_coverage_reconcile_per_call_and_bucket() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("totals.db").display());
        let store = Store::connect(&url).await.unwrap();
        sqlx::raw_sql(
            "WITH samples(id, kind, at_ms, input, output, reads, writes, reported) AS (VALUES
                ('gemini', 'plugin', 1, 120, NULL, 80, NULL, 135),
                ('explicit-zero', 'openai-chat', 2, 7, 2, NULL, NULL, 0),
                ('total-only', 'openai-responses', 3, NULL, NULL, NULL, NULL, 11),
                ('fallback', 'anthropic', 60000, 7, 2, 3, 1, -1),
                ('read-only', 'anthropic', 60001, NULL, NULL, 2, -1, NULL),
                ('output-zero', 'openai-chat', 60002, -1, 0, NULL, NULL, NULL),
                ('invalid', 'openai-chat', 60003, 3, -1, 4, NULL, -1),
                ('zero-only', 'openai-chat', 180000, NULL, NULL, NULL, NULL, 0)
             ) INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
                request_type, request_url, model_id, display_name, status, created_at_ms,
                message_count, tool_count, detailed, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, total_tokens, input_per_million, output_per_million,
                cache_read_per_million, cache_write_per_million
             ) SELECT id, id, id, 0, kind, '', kind, '', id, id, 'completed', at_ms,
                      1, 0, 0, input, output, reads, writes, reported, 1000000, 1000000,
                      1000000, 1000000 FROM samples;
             INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
             VALUES ('official', 'cursor_official', 'completed', 120000);",
        )
        .execute(store.pool())
        .await
        .unwrap();

        let overview = store
            .overview(Some(0), Some(5 * MINUTE_MS), None, Some(MINUTE_MS))
            .await
            .unwrap();
        let metrics = &overview.metrics;
        assert_eq!(metrics.llm_calls, 9);
        let (combined, calendar) = store
            .overview_with_calendar(0, 5 * MINUTE_MS, None, DAY_MS)
            .await
            .unwrap();
        assert_eq!(combined, overview);
        let day = calendar.last().unwrap();
        assert_eq!(day.total_tokens, metrics.token_usage);
        assert_eq!(day.measured_calls, metrics.measured_calls);
        assert_eq!(day.unknown_total_calls, metrics.unknown_total_calls);
        assert_eq!(metrics.measured_calls, 7);
        assert_eq!(metrics.unknown_total_calls, 4);
        assert_eq!(metrics.unknown_usage_calls, 7);
        assert_eq!(metrics.unknown_cost_calls, 7);
        assert_eq!(metrics.estimated_cost_usd, 22.0);
        assert_eq!(metrics.token_usage, 161);
        assert_eq!(metrics.prompt_tokens, 140);
        assert_eq!(metrics.output_tokens, 4);
        assert_eq!(metrics.input_calls, 3);
        assert_eq!(metrics.cache_read_calls, 3);
        assert_eq!(metrics.cache_write_calls, 1);
        assert_eq!(metrics.output_calls, 3);

        let buckets = &overview.token_usage_series;
        assert_eq!(buckets.len(), 5);
        for (bucket, (calls, measured, unknown_total, unknown_usage, coverage, total)) in
            buckets.iter().zip([
                (3, 3, 0, 2, [2, 1, 0, 1], 146),
                (4, 3, 3, 3, [1, 2, 1, 2], 15),
                (1, 0, 1, 1, [0, 0, 0, 0], 0),
                (1, 1, 0, 1, [0, 0, 0, 0], 0),
                (0, 0, 0, 0, [0, 0, 0, 0], 0),
            ])
        {
            assert_eq!(bucket.llm_calls, calls);
            assert_eq!(bucket.measured_calls, measured);
            assert_eq!(bucket.unknown_total_calls, unknown_total);
            assert_eq!(bucket.unknown_usage_calls, unknown_usage);
            assert_eq!(bucket.token_usage, total);
            assert_eq!(bucket.total_tokens(), total);
            assert_eq!(
                [
                    bucket.input_calls,
                    bucket.cache_read_calls,
                    bucket.cache_write_calls,
                    bucket.output_calls,
                ],
                coverage
            );
        }
        assert_eq!(buckets[0].input_tokens, 47);
        assert_eq!(buckets[0].output_tokens, 2);
        assert_eq!(buckets[0].cache_read_tokens, 80);
        assert_eq!(buckets[1].cache_read_tokens, 5);
        assert_eq!(buckets[1].cache_write_tokens, 1);
        store.close().await;
    }

    #[tokio::test]
    async fn trend_includes_partial_first_and_last_buckets_for_the_entire_selected_range() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("trend.db").display());
        let store = Store::connect(&url).await.unwrap();
        for duration in [HOUR_MS, 60 * HOUR_MS, 365 * DAY_MS] {
            let start = 15_000;
            let end = start + duration;
            sqlx::query(
                "WITH samples(at_ms, input, output) AS (VALUES
                    (?1 - 1, 100, 100), (?1, 9, NULL), (?2 - 1, 10, 2), (?2, 100, 100)
                 ) INSERT INTO llm_calls(
                    call_id, run_id, conversation_id, provider_call_index, model_hash,
                    provider_type, provider_url, request_type, request_url, model_id,
                    display_name, status, created_at_ms, message_count, tool_count,
                    detailed, input_tokens, output_tokens
                 ) SELECT ?3 || '-' || at_ms, ?3, ?3, at_ms, ?3, 'openai-chat', '',
                          'openai-chat', '', ?3, ?3, 'completed', at_ms, 1, 0, 0, input, output
                   FROM samples",
            )
            .bind(start)
            .bind(end)
            .bind(duration.to_string())
            .execute(store.pool())
            .await
            .unwrap();
            let filter = format!(r#"["{duration}"]"#);
            let overview = store
                .overview(Some(start), Some(end), Some(&filter), None)
                .await
                .unwrap();
            let series = &overview.token_usage_series;
            assert_eq!(overview.metrics.llm_calls, 2);
            assert_eq!(overview.metrics.token_usage, 21);
            assert_eq!(overview.metrics.unknown_usage_calls, 1);
            assert_eq!(series[0].bucket_start_ms, 0, "{duration}ms");
            assert_eq!(series[0].unknown_usage_calls, 1);
            assert_eq!(series[0].total_tokens(), 9);
            assert_eq!(series.last().unwrap().bucket_start_ms, duration);
            assert_eq!(series.last().unwrap().total_tokens(), 12);
        }
        store.close().await;
    }

    #[tokio::test]
    async fn price_coverage_matches_call_details_for_both_overview_indexes() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "WITH samples(id, price, output, reads, writes) AS (VALUES
                ('missing', NULL, 0, 50, 25), ('free', 0, 0, 50, 25),
                ('priced', 1000000, 10, 50, 25), ('invalid', 1000000, -1, 50, 25),
                ('partial', 1000000, NULL, 50, 25), ('negative', 1000000, 0, -1, 25)
             ) INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
                provider_url, request_type, request_url, model_id, display_name, status,
                created_at_ms, message_count, tool_count, detailed, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, input_per_million, output_per_million,
                cache_read_per_million, cache_write_per_million
             ) SELECT id, id, id, 0, 'selected', 'anthropic', '', 'anthropic', '', id, id,
                      'completed', 1, 1, 0, 0, 100, output, reads, writes, price, price, price, price
               FROM samples",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let page = store.call_page(1, 10, Default::default()).await.unwrap();
        assert_eq!(page.total, 6);
        for row in &page.calls {
            let expected = match row.call_id.as_str() {
                "free" => Some(0.0),
                "priced" => Some(185.0),
                _ => None,
            };
            assert_eq!(row.estimated_cost_usd, expected, "{}", row.call_id);
        }
        for filter in [None, Some(r#"["selected"]"#)] {
            let (overview, days) = store
                .overview_with_calendar(0, DAY_MS, filter, DAY_MS)
                .await
                .unwrap();
            let metrics = overview.metrics;
            assert_eq!(metrics.llm_calls, 6);
            assert_eq!(metrics.unknown_cost_calls, 4);
            assert_eq!(metrics.estimated_cost_usd, 185.0);
            assert_eq!(metrics.estimated_cache_cost_usd, 75.0);
            assert_eq!(metrics.estimated_saved_cost_usd, 0.0);
            assert_eq!(metrics.cache_read_tokens, 250);
            assert_eq!(metrics.cache_write_tokens, 125);
            assert_eq!(metrics.token_usage, 885);
            assert_eq!(days.last().unwrap().total_tokens, metrics.token_usage);
        }
        store.close().await;
    }

    #[tokio::test]
    async fn cache_costs_and_partial_usage_reconcile_across_protocols() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("cache.db").display());
        let store = Store::connect(&url).await.unwrap();
        sqlx::query(
            "WITH samples(id, kind, input, output, reads, writes) AS (VALUES
                ('cached', 'openai-responses', 1000000, 1000000, 750000, 250000),
                ('separate', 'anthropic', 500000, 0, 1000000, 250000),
                ('uncached', 'openai-chat', 1000000, 0, NULL, NULL),
                ('excess', 'openai-chat', 1000000, 20, 750000, 250001),
                ('negative', 'openai-chat', 100, 5, -2, NULL),
                ('partial-input', 'anthropic', NULL, 1, 1, NULL),
                ('partial-output', 'openai-chat', 2, NULL, 1, NULL)
             )
             INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
                request_type, request_url, model_id, display_name, status, created_at_ms,
                message_count, tool_count, detailed, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, input_per_million, output_per_million, cache_read_per_million,
                cache_write_per_million
             ) SELECT id, id, id, 0, kind, '', kind, '', id, id, 'completed', 1,
                      1, 0, 0, input, output, reads, writes, 2, 4, 1, 3 FROM samples",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let page = store.call_page(1, 20, Default::default()).await.unwrap();
        assert_eq!(page.total, 7);
        for row in &page.calls {
            let expected = match row.call_id.as_str() {
                "cached" => Some(5.5),
                "separate" => Some(2.75),
                "uncached" => Some(2.0),
                _ => None,
            };
            assert_eq!(row.estimated_cost_usd, expected, "{}", row.call_id);
        }
        let overview = store
            .overview(Some(0), Some(100), None, None)
            .await
            .unwrap();
        let totals = overview.metrics;
        assert_eq!(totals.unknown_cost_calls, 4);
        assert_eq!(totals.estimated_cost_usd, 10.25);
        assert_eq!(totals.estimated_cache_cost_usd, 3.25);
        assert_eq!(totals.estimated_saved_cost_usd, 1.75);
        assert_eq!(totals.unknown_usage_calls, 4);
        assert_eq!(totals.input_calls, 4);
        assert_eq!(totals.cache_read_calls, 4);
        assert_eq!(totals.cache_write_calls, 2);
        assert_eq!(totals.output_calls, 6);
        assert_eq!(totals.cache_hit_calls, 3);
        assert_eq!(totals.cache_hit_rate, Some(1_750_001.0 / 2_250_002.0));
        assert_eq!(totals.cache_reuse_calls, 2);
        assert_eq!(totals.cache_reuse_rate, Some(1_750_000.0 / 2_750_000.0));
        assert_eq!(totals.input_tokens, 1_500_001);
        assert_eq!(totals.cache_read_tokens, 1_750_002);
        assert_eq!(totals.cache_write_tokens, 500_000);
        assert_eq!(totals.output_tokens, 1_000_026);
        assert_eq!(overview.token_usage_series.len(), 1);
        let bucket = &overview.token_usage_series[0];
        assert_eq!(bucket.unknown_usage_calls, totals.unknown_usage_calls);
        assert_eq!(bucket.total_tokens(), totals.token_usage);
        store.close().await;
    }

    #[tokio::test]
    async fn cache_rates_only_weight_calls_with_matching_reported_fields_in_scope() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("coverage.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        sqlx::query(
            "WITH samples(at_ms, model, input, output, reads, writes) AS (VALUES
                (1, 'selected', NULL, NULL, NULL, NULL),
                (2, 'selected', NULL, 1, 100, 5),
                (3, 'selected', 80, NULL, NULL, 5),
                (4, 'selected', 0, 0, 0, 0),
                (5, 'selected', 0, NULL, 100, 0),
                (6, 'selected', 80, NULL, 20, 100),
                (7, 'selected', 20, -1, 0, NULL),
                (8, 'selected', 10, 1, 2, -1),
                (9, 'selected', 0, NULL, 0, 5),
                (5, 'other', 4000, 1, 1000, 1)
             )
             INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
                provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
                message_count, tool_count, detailed, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens
             ) SELECT model || at_ms, model, model, at_ms, model, 'anthropic', '', 'anthropic', '',
                      model, model, 'completed', at_ms, 1, 0, 0, input, output, reads, writes FROM samples",
        )
        .execute(store.pool())
        .await
        .unwrap();

        for (start, end, coverage, hit, reuse) in [
            (1, 2, [0, 0, 0, 0], (0, None), (0, None)),
            (2, 4, [1, 1, 2, 1], (0, None), (0, None)),
            (4, 5, [1, 1, 1, 1], (1, None), (1, None)),
            (5, 6, [1, 1, 1, 0], (1, Some(1.0)), (1, Some(1.0))),
            (2, 7, [4, 4, 5, 2], (3, Some(0.6)), (3, Some(0.4))),
            (7, 8, [1, 1, 0, 0], (1, Some(0.0)), (0, None)),
            (8, 9, [0, 0, 0, 1], (0, None), (0, None)),
            (9, 10, [1, 1, 1, 0], (1, None), (1, Some(0.0))),
        ] {
            let totals = store
                .overview(Some(start), Some(end), Some(r#"["selected"]"#), None)
                .await
                .unwrap()
                .metrics;
            assert_eq!(totals.llm_calls, end - start);
            let counts = [
                totals.input_calls,
                totals.cache_read_calls,
                totals.cache_write_calls,
                totals.output_calls,
            ];
            assert_eq!(counts, coverage, "{start}..{end}");
            let actual_hit = (totals.cache_hit_calls, totals.cache_hit_rate);
            let actual_reuse = (totals.cache_reuse_calls, totals.cache_reuse_rate);
            assert_eq!(actual_hit, hit, "{start}..{end}");
            assert_eq!(actual_reuse, reuse, "{start}..{end}");
        }
        store.close().await;
    }
}
