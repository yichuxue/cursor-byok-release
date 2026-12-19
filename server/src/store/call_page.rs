use super::{
    overview::{CACHE_READ_TOKENS, CACHE_WRITE_TOKENS, TOTAL_TOKENS},
    Store,
};
use crate::{
    calls,
    model::{SelectionReason, SendState},
    Result,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod benchmark;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallMetric {
    Tokens,
    CacheHit,
    Cost,
    TokensMissing,
    CacheHitMissing,
    CostMissing,
}

impl CallMetric {
    fn missing(self) -> bool {
        matches!(
            self,
            Self::TokensMissing | Self::CacheHitMissing | Self::CostMissing
        )
    }

    fn predicate(self) -> &'static str {
        match self {
            Self::Tokens => "has_measured_tokens = 1",
            Self::TokensMissing => "has_measured_tokens = 0",
            Self::CacheHit => "has_cache_hit_data = 1",
            Self::CacheHitMissing => "has_cache_hit_data = 0",
            Self::Cost => "has_estimated_cost = 1",
            Self::CostMissing => "has_estimated_cost = 0",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallSearchMode {
    #[default]
    Text,
    CallId,
    SessionId,
}

#[derive(Clone, Default)]
pub struct CallFilter<'query> {
    pub status: Option<&'query str>,
    pub source: Option<&'query str>,
    pub search: &'query str,
    pub search_mode: CallSearchMode,
    pub routes: &'query [String],
    pub range: Option<std::ops::Range<i64>>,
    pub model_ids: &'query [String],
    pub metric: Option<CallMetric>,
}

pub struct CallPage {
    pub page: i64,
    pub total: i64,
    pub calls: Vec<CallRecord>,
}

#[derive(sqlx::FromRow)]
pub struct CallRecord {
    pub call_id: String,
    pub model_id: String,
    pub response_model_id: Option<String>,
    pub destination: Option<String>,
    pub protocol: String,
    pub selection_reason: Option<SelectionReason>,
    pub reasoning_effort: Option<String>,
    pub fast: Option<bool>,
    pub context_window_tokens: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub http_status: Option<i64>,
    pub status: String,
    pub send_state: SendState,
    pub created_at_ms: i64,
    pub duration_ms: Option<i64>,
    pub input_tokens: Option<i64>,
    pub fresh_input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub input_per_million: Option<f64>,
    pub output_per_million: Option<f64>,
    pub cache_read_per_million: Option<f64>,
    pub cache_write_per_million: Option<f64>,
    pub estimated_cost_usd: Option<f64>,
    pub route: String,
    pub conversation_id: String,
}

const COLUMNS: &str = "call_id, model_id, status, send_state, created_at_ms, duration_ms,
                       input_tokens, output_tokens, total_tokens, input_per_million, output_per_million,
                       cache_read_per_million, cache_write_per_million, estimated_cost_usd, route, conversation_id,
                       response_model_id, destination, protocol, selection_reason, reasoning_effort,
                       fast, context_window_tokens, ttft_ms, http_status, fresh_input_tokens, cache_read_tokens, cache_write_tokens";
pub(super) const OFFICIAL_TRACES: &str = "FROM cursor_run_traces WHERE route = 'cursor_official'";

fn trimmed_search(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

pub fn blank_identifier(value: &str) -> bool {
    trimmed_search(value).is_empty()
}

pub(super) fn page_queries(filter: &CallFilter<'_>) -> (String, String, Option<String>) {
    let search = trimmed_search(filter.search);
    let mut provider_scope = match filter.source {
        Some("cursor_official") => "WHERE 0".into(),
        Some(_) => "WHERE history_source = ?7".into(),
        None => String::new(),
    };
    let mut restrict_provider = |predicate: &str| {
        provider_scope.push_str(if provider_scope.is_empty() {
            "WHERE "
        } else {
            " AND "
        });
        provider_scope.push_str(predicate);
    };
    if !filter.model_ids.is_empty() {
        restrict_provider("model_hash IN (SELECT value FROM json_each(?6))");
    }
    if let Some(metric) = filter.metric {
        restrict_provider(metric.predicate());
    }
    let metric_only = filter.metric.is_some()
        && filter.source.is_none()
        && filter.model_ids.is_empty()
        && filter.status.is_none()
        && filter.search_mode == CallSearchMode::Text
        && search.is_empty();
    let provider_index = if metric_only {
        "INDEXED BY llm_calls_metric_created"
    } else {
        ""
    };
    let official_scope = if !filter.model_ids.is_empty()
        || !matches!(filter.source, None | Some("cursor_official"))
        || filter.metric.is_some_and(|metric| !metric.missing())
    {
        "AND 0"
    } else {
        match filter.search_mode {
            CallSearchMode::Text => "",
            CallSearchMode::CallId if filter.search.starts_with("cursor:") => {
                "AND request_id = CAST(substr(CAST(?2 AS BLOB), 8) AS TEXT)"
            }
            CallSearchMode::CallId => "AND 0",
            CallSearchMode::SessionId => "AND conversation_id = ?2",
        }
    };
    match filter.search_mode {
        CallSearchMode::Text => {}
        CallSearchMode::CallId => restrict_provider("call_id = ?2"),
        CallSearchMode::SessionId => restrict_provider("conversation_id = ?2"),
    }
    let sources = |official: &str| {
        format!(
            "WITH provider_calls({COLUMNS}, searchable) AS (
                SELECT call_id, model_id, status, send_state, created_at_ms, duration_ms, input_tokens, output_tokens,
                       {TOTAL_TOKENS}, input_per_million, output_per_million,
                       cache_read_per_million, cache_write_per_million, CAST(estimated_cost_usd AS REAL),
                       CASE WHEN instr(call_id, '{agents}') = 1 THEN 'cursor_agents_window' ELSE history_source END,
                       CASE WHEN instr(call_id, '{test}') = 1 OR conversation_id = call_id
                            THEN '' ELSE conversation_id END,
                       response_model_id, request_url, request_type, selection_reason,
                       CASE WHEN reasoning_effort IN ('{efforts}') THEN reasoning_effort END,
                       fast, CASE WHEN typeof(context_window_tokens) = 'integer' AND context_window_tokens BETWEEN 1 AND 2147483647
                                  THEN context_window_tokens END,
                       ttft_ms, http_status, fresh_input_tokens, {CACHE_READ_TOKENS}, {CACHE_WRITE_TOKENS},
                       CAST(replace(replace(lower(model_id || char(0) || call_id || char(0) ||
                           CASE WHEN instr(call_id, '{test}') = 1 THEN '' ELSE conversation_id END
                       ), 'ſ', 's'), 'K', 'k') AS BLOB)
                FROM llm_calls {provider_index} {provider_scope}
             ), official_calls({COLUMNS}, searchable) AS (
                SELECT 'cursor:' || request_id, COALESCE(model_id, 'Cursor'), status,
                       CASE WHEN first_response_at_ms IS NOT NULL OR http_status IS NOT NULL OR response_bytes > 0
                            THEN 'response_received' ELSE 'unknown' END, received_at_ms,
                       MAX(0, finished_at_ms - received_at_ms), NULL, NULL, NULL,
                       NULL, NULL, NULL, NULL, NULL, route,
                       CASE WHEN conversation_id IS NULL OR conversation_id = request_id
                                 OR conversation_id = 'cursor:' || request_id
                            THEN '' ELSE conversation_id END,
                       NULL, NULL, 'cursor-run-sse', NULL, NULL, NULL, NULL, NULL, http_status, NULL, NULL, NULL,
                       CAST(replace(replace(lower(COALESCE(model_id, 'Cursor') || char(0) || 'cursor:' || request_id ||
                           char(0) || COALESCE(conversation_id, request_id)
                       ), 'ſ', 's'), 'K', 'k') AS BLOB)
                {official} {official_scope}
             )",
            agents = calls::AGENTS_WINDOW,
            test = calls::MODEL_TEST,
            efforts = crate::model::RECORDED_EFFORTS.join("','"),
        )
    };
    let mut conditions = Vec::new();
    if filter.status.is_some() {
        conditions.push("status = ?1".to_owned());
    }
    if filter.range.is_some() {
        conditions.push("created_at_ms >= ?4 AND created_at_ms < ?5".to_owned());
    }
    if filter.search_mode == CallSearchMode::SessionId {
        conditions.push("conversation_id <> ''".to_owned());
    }
    let indexed_text = filter.search_mode == CallSearchMode::Text
        && !search.is_empty()
        && search.is_ascii()
        && !search.contains('\0');
    let pattern = if filter.search_mode != CallSearchMode::Text {
        (!search.is_empty()).then(|| filter.search.to_owned())
    } else if search.is_empty() {
        None
    } else {
        let (predicate, pattern) = if indexed_text {
            (
                "instr(searchable, CAST(?2 AS BLOB))",
                search.to_ascii_lowercase(),
            )
        } else {
            (
                "model_id REGEXP ?2 OR call_id REGEXP ?2 OR conversation_id REGEXP ?2",
                format!("(?i){}", regex::escape(search)),
            )
        };
        let routes = if !filter.routes.is_empty() {
            " OR route IN (SELECT value FROM json_each(?3))"
        } else {
            ""
        };
        conditions.push(format!("({predicate}{routes})"));
        Some(pattern)
    };
    let predicates = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };
    let count_sources = if official_scope.is_empty()
        && (indexed_text || (metric_only && filter.range.is_some()))
    {
        sources("FROM cursor_run_traces INDEXED BY cursor_official_status_search WHERE route = 'cursor_official'")
    } else {
        sources(OFFICIAL_TRACES)
    };
    let count_sql = format!(
        "{count_sources} SELECT (SELECT COUNT(*) FROM provider_calls {predicates})
                            + (SELECT COUNT(*) FROM official_calls {predicates})"
    );
    let page_sources = if filter.status.is_some() || filter.search_mode != CallSearchMode::Text {
        count_sources
    } else {
        sources("FROM cursor_run_traces INDEXED BY cursor_run_traces_received WHERE route = 'cursor_official'")
    };
    let calls_sql = format!(
        "{page_sources}
             SELECT {COLUMNS} FROM provider_calls {predicates}
             UNION ALL
             SELECT {COLUMNS} FROM official_calls {predicates}
             ORDER BY created_at_ms DESC, call_id DESC, route ASC LIMIT ?8 OFFSET ?9"
    );
    (count_sql, calls_sql, pattern)
}

impl Store {
    pub(crate) async fn call_page(
        &self,
        page: i64,
        page_size: i64,
        filter: CallFilter<'_>,
    ) -> Result<CallPage> {
        let (count_sql, calls_sql, pattern) = page_queries(&filter);
        let routes = serde_json::to_string(filter.routes)?;
        let start = filter.range.as_ref().map(|range| range.start);
        let end = filter.range.as_ref().map(|range| range.end);
        let models = serde_json::to_string(filter.model_ids)?;
        let mut transaction = self.pool.begin().await?;
        let total: i64 = sqlx::query_scalar(&count_sql)
            .bind(filter.status)
            .bind(&pattern)
            .bind(&routes)
            .bind(start)
            .bind(end)
            .bind(&models)
            .bind(filter.source)
            .fetch_one(&mut *transaction)
            .await?;
        if total == 0 {
            transaction.commit().await?;
            return Ok(CallPage {
                page: 1,
                total,
                calls: Vec::new(),
            });
        }
        let page_size = page_size.clamp(1, 100);
        let page = page.clamp(1, (total - 1).max(0) / page_size + 1);
        let mut calls = sqlx::query_as::<_, CallRecord>(&calls_sql)
            .bind(filter.status)
            .bind(pattern)
            .bind(routes)
            .bind(start)
            .bind(end)
            .bind(models)
            .bind(filter.source)
            .bind(page_size)
            .bind((page - 1) * page_size)
            .fetch_all(&mut *transaction)
            .await?;
        transaction.commit().await?;
        for call in &mut calls {
            call.destination = call.destination.as_deref().and_then(calls::destination);
            if blank_identifier(&call.conversation_id) {
                call.conversation_id.clear();
            }
        }
        Ok(CallPage { page, total, calls })
    }
}
