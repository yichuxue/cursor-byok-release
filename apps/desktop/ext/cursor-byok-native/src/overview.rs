use std::{
    sync::{Arc, Mutex},
    time::SystemTime,
};

use cursor_server::model::TokenUsageGranularity;
use nsh_core::prelude::*;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;

const DAY_MS: i64 = 86_400_000;
const YEAR_MS: i64 = 365 * DAY_MS;

#[derive(Default)]
pub(crate) struct OverviewQueries {
    latest: Mutex<Latest>,
    running: AsyncMutex<()>,
}

#[derive(Default)]
struct Latest {
    id: Option<u64>,
    cancellation: Option<CancellationToken>,
}

pub(crate) struct ActiveOverview {
    queries: Arc<OverviewQueries>,
    id: u64,
    cancellation: CancellationToken,
}

impl Drop for ActiveOverview {
    fn drop(&mut self) {
        let mut latest = self.queries.latest.lock().unwrap();
        if latest.id == Some(self.id) {
            latest.cancellation.take();
        }
    }
}

impl ActiveOverview {
    pub(crate) async fn run(
        self,
        query: impl Future<Output = Result<Usage, String>>,
    ) -> Result<Usage, String> {
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => {},
            result = async {
                let _slot = self.queries.running.lock().await;
                query.await
            } => {
                if !self.cancellation.is_cancelled() {
                    return result;
                }
            },
        }
        Err("overview cancelled".into())
    }
}

fn request_id(value: &str) -> Result<u64, String> {
    if value.len() > 16 || value.starts_with('+') || (value.len() > 1 && value.starts_with('0')) {
        return Err("invalid overview request id".into());
    }
    value
        .parse()
        .map_err(|_| "invalid overview request id".into())
}

pub(crate) fn validate_range(start_ms: i64, end_ms: i64) -> Result<(), String> {
    if start_ms < 0 || end_ms <= start_ms || end_ms - start_ms > YEAR_MS {
        return Err("invalid overview range".into());
    }
    Ok(())
}

#[derive(JsObject)]
pub struct UsageBucket {
    pub start_ms: i64,
    pub requests: i64,
    pub total_tokens: i64,
    pub unknown_total_calls: i64,
    pub measured_calls: i64,
    pub unknown_usage_calls: i64,
    pub input_calls: i64,
    pub cache_read_calls: i64,
    pub cache_write_calls: i64,
    pub output_calls: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub cache_write_tokens: i64,
    pub output_tokens: i64,
}

#[derive(JsObject)]
pub struct UsageDay {
    pub start_ms: i64,
    pub total_tokens: i64,
    pub unknown_total_calls: i64,
    pub measured_calls: i64,
}

#[derive(JsObject)]
pub struct Usage {
    pub requests: i64,
    pub successful: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub interrupted: i64,
    pub running: i64,
    pub total_tokens: i64,
    pub unknown_total_calls: i64,
    pub measured_calls: i64,
    pub unknown_usage_calls: i64,
    pub unknown_cost_calls: i64,
    pub input_calls: i64,
    pub cache_read_calls: i64,
    pub cache_write_calls: i64,
    pub output_calls: i64,
    pub cache_hit_rate: Option<f64>,
    pub cache_hit_calls: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub cache_write_tokens: i64,
    pub output_tokens: i64,
    pub cost: f64,
    pub cache_cost: f64,
    pub saved_cost: f64,
    pub granularity: String,
    pub series: Vec<UsageBucket>,
    pub calendar: Vec<UsageDay>,
}

impl Runtime {
    pub(crate) fn start_overview(&self, request: &str) -> Result<ActiveOverview, String> {
        let id = request_id(request)?;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        let mut latest = self.overview_queries.latest.lock().unwrap();
        if latest.id.is_some_and(|previous| previous >= id) {
            return Err("stale overview request".into());
        }
        let cancellation = self.shutdown.child_token();
        latest.id = Some(id);
        if let Some(previous) = latest.cancellation.replace(cancellation.clone()) {
            previous.cancel();
        }
        Ok(ActiveOverview {
            queries: self.overview_queries.clone(),
            id,
            cancellation,
        })
    }

    pub(crate) fn cancel_overview(&self, request: &str) -> Result<(), String> {
        let id = request_id(request)?;
        let mut latest = self.overview_queries.latest.lock().unwrap();
        if latest.id == Some(id)
            && let Some(active) = latest.cancellation.take()
        {
            active.cancel();
        }
        Ok(())
    }

    pub async fn overview(
        &self,
        start_ms: i64,
        end_ms: i64,
        model_ids: Vec<String>,
    ) -> Result<Usage, String> {
        validate_range(start_ms, end_ms)?;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| "invalid clock")?
            .as_millis() as i64;
        let calendar_end = (now / DAY_MS + 1) * DAY_MS;
        let filter = (!model_ids.is_empty())
            .then(|| serde_json::to_string(&model_ids))
            .transpose()
            .map_err(|_| "invalid model filter")?;
        let gateway = self.gateway().await?;
        let control = gateway.control();
        let (overview, calendar) = control
            .overview_with_calendar(start_ms, end_ms, filter.as_deref(), calendar_end)
            .await
            .map_err(|_| "overview failed")?;
        let metrics = overview.metrics;
        Ok(Usage {
            requests: metrics.llm_calls,
            successful: metrics.successful_calls,
            failed: metrics.failed_calls,
            cancelled: metrics.cancelled_calls,
            interrupted: metrics.interrupted_calls,
            running: metrics.running_calls,
            total_tokens: metrics.token_usage,
            unknown_total_calls: metrics.unknown_total_calls,
            measured_calls: metrics.measured_calls,
            unknown_usage_calls: metrics.unknown_usage_calls,
            unknown_cost_calls: metrics.unknown_cost_calls,
            input_calls: metrics.input_calls,
            cache_read_calls: metrics.cache_read_calls,
            cache_write_calls: metrics.cache_write_calls,
            output_calls: metrics.output_calls,
            cache_hit_rate: metrics.cache_hit_rate,
            cache_hit_calls: metrics.cache_hit_calls,
            input_tokens: metrics.input_tokens,
            cached_tokens: metrics.cache_read_tokens,
            cache_write_tokens: metrics.cache_write_tokens,
            output_tokens: metrics.output_tokens,
            cost: metrics.estimated_cost_usd,
            cache_cost: metrics.estimated_cache_cost_usd,
            saved_cost: metrics.estimated_saved_cost_usd,
            granularity: match overview.token_usage_granularity {
                TokenUsageGranularity::Minute => "minute",
                TokenUsageGranularity::Hour => "hour",
                TokenUsageGranularity::Day => "day",
            }
            .into(),
            series: overview
                .token_usage_series
                .into_iter()
                .map(|bucket| UsageBucket {
                    start_ms: bucket.bucket_start_ms,
                    requests: bucket.llm_calls,
                    total_tokens: bucket.token_usage,
                    unknown_total_calls: bucket.unknown_total_calls,
                    measured_calls: bucket.measured_calls,
                    unknown_usage_calls: bucket.unknown_usage_calls,
                    input_calls: bucket.input_calls,
                    cache_read_calls: bucket.cache_read_calls,
                    cache_write_calls: bucket.cache_write_calls,
                    output_calls: bucket.output_calls,
                    input_tokens: bucket.input_tokens,
                    cached_tokens: bucket.cache_read_tokens,
                    cache_write_tokens: bucket.cache_write_tokens,
                    output_tokens: bucket.output_tokens,
                })
                .collect(),
            calendar: calendar
                .into_iter()
                .map(|day| UsageDay {
                    start_ms: day.start_ms,
                    total_tokens: day.total_tokens,
                    unknown_total_calls: day.unknown_total_calls,
                    measured_calls: day.measured_calls,
                })
                .collect(),
        })
    }
}
