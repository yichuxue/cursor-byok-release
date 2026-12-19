use super::{
    model_filter, saturating_token_sum, Result, Row, SqliteConnection, UsageDay, DAY_MS,
    OVERVIEW_DAYS,
};

#[cfg(test)]
mod tests;

fn query(filtered: bool) -> String {
    let index = super::usage_index(filtered);
    let models = model_filter(filtered);
    let total = saturating_token_sum("accounted_tokens");
    format!(
        "WITH RECURSIVE days(start_ms) AS (
             SELECT ?1 UNION ALL SELECT start_ms + {DAY_MS} FROM days WHERE start_ms < ?2 - {DAY_MS}
         )
         SELECT start_ms,
                (SELECT json_array({total}, COUNT(*) FILTER (WHERE has_measured_tokens),
                                   COUNT(*) FILTER (WHERE incomplete_total))
                 FROM llm_calls INDEXED BY {index}
                 WHERE created_at_ms >= start_ms AND created_at_ms < start_ms + {DAY_MS} {models}
                ) AS usage,
                (SELECT COUNT(*) FROM cursor_run_traces INDEXED BY cursor_official_calendar_received
                 WHERE route = 'cursor_official' AND ?3 IS NULL
                   AND received_at_ms >= start_ms AND received_at_ms < start_ms + {DAY_MS}
                ) AS official
         FROM days"
    )
}

pub(super) async fn read(
    connection: &mut SqliteConnection,
    end_ms: i64,
    model_hashes: Option<&str>,
) -> Result<Vec<UsageDay>> {
    let start_ms = end_ms
        .checked_sub(OVERVIEW_DAYS as i64 * DAY_MS)
        .ok_or_else(|| crate::Error::Config("invalid calendar range".into()))?;
    let rows = sqlx::query(&query(model_hashes.is_some()))
        .bind(start_ms)
        .bind(end_ms)
        .bind(model_hashes)
        .fetch_all(connection)
        .await?;
    let mut calendar = Vec::with_capacity(OVERVIEW_DAYS as usize);
    for row in rows {
        let [total_tokens, measured_calls, incomplete]: [i64; 3] =
            serde_json::from_str(row.try_get("usage")?)?;
        calendar.push(UsageDay {
            start_ms: row.try_get("start_ms")?,
            total_tokens,
            measured_calls,
            unknown_total_calls: incomplete + row.try_get::<i64, _>("official")?,
        });
    }
    calendar.sort_unstable_by_key(|day| day.start_ms);
    Ok(calendar)
}
