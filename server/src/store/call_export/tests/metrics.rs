use super::{export, history, CallFilter, Store};
use crate::store::CallMetric;

async fn check_export(store: &Store, filter: CallFilter<'_>, expected: &[String]) {
    let (summary, value, text) = export(store, filter.clone()).await;
    assert!(!text.contains("PRIVATE_"));
    assert!(!summary.truncated);
    assert_eq!(summary.total_calls, expected.len() as i64);
    assert_eq!(summary.exported_calls, summary.total_calls);
    let calls = value["calls"].as_array().unwrap();
    assert_eq!(calls.len(), expected.len());
    for (index, rows) in calls.chunks(37).enumerate() {
        let number = index as i64 + 1;
        let page = store.call_page(number, 37, filter.clone()).await.unwrap();
        assert_eq!((page.page, page.total), (number, summary.total_calls));
        assert_eq!(page.calls.len(), rows.len());
        for (row, call) in rows.iter().zip(page.calls) {
            assert_eq!(row["call_id"], call.call_id);
        }
    }
    for (row, id) in calls.iter().zip(expected) {
        assert_eq!(row["call_id"], id.as_str());
    }
    let attempts = if expected.iter().any(|id| id == "cursor-editor-251") {
        2
    } else {
        0
    };
    assert_eq!(summary.exported_attempts, attempts);
}

#[tokio::test]
async fn every_metric_and_its_complement_reconcile_across_export_pages() {
    let (_directory, store) = history().await;
    sqlx::query(
        "UPDATE llm_calls SET
            total_tokens = CASE WHEN provider_call_index % 16 = 1 THEN 0 ELSE -1 END,
            output_tokens = CASE WHEN provider_call_index % 16 = 4 THEN NULL
                                 WHEN provider_call_index % 2 = 0 THEN 0 ELSE -1 END,
            cache_read_tokens = CASE WHEN provider_call_index % 16 = 2 THEN NULL
                                     WHEN provider_call_index % 2 = 0 THEN 0 ELSE -1 END,
            input_per_million = 0, output_per_million = 0,
            cache_read_per_million = 0, cache_write_per_million = 0",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let metrics = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(metrics.llm_calls, 252);
    assert_eq!(metrics.cache_hit_rate, None);
    assert_eq!(metrics.estimated_cost_usd, 0.0);
    for (known, missing, count) in [
        (
            CallMetric::Tokens,
            CallMetric::TokensMissing,
            metrics.measured_calls,
        ),
        (
            CallMetric::CacheHit,
            CallMetric::CacheHitMissing,
            metrics.cache_hit_calls,
        ),
        (
            CallMetric::Cost,
            CallMetric::CostMissing,
            metrics.llm_calls - metrics.unknown_cost_calls,
        ),
    ] {
        let mut measured = Vec::new();
        let mut excluded = vec![String::from("cursor:official")];
        for number in (1..=251).rev() {
            let even = number % 2 == 0;
            let included = match known {
                CallMetric::Tokens => even || number % 16 == 1,
                CallMetric::CacheHit => even && number % 16 != 2,
                CallMetric::Cost => even && number % 16 != 4,
                _ => unreachable!(),
            };
            let id = format!("cursor-editor-{number:03}");
            if included {
                measured.push(id);
            } else {
                excluded.push(id);
            }
        }
        assert_eq!(measured.len() as i64, count);
        assert_eq!(excluded.len() as i64, metrics.llm_calls - count);
        for (metric, expected) in [(known, measured), (missing, excluded)] {
            assert!(expected.len() > 100);
            let filter = CallFilter {
                metric: Some(metric),
                ..Default::default()
            };
            check_export(&store, filter, &expected).await;
        }
    }
}

#[tokio::test]
async fn metric_exports_intersect_status_source_search_model_and_half_open_dates() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET input_tokens = 3, output_tokens = 1, cache_read_tokens = 1,
                input_per_million = 1, output_per_million = 1,
                cache_read_per_million = 1, cache_write_per_million = 1
         WHERE provider_call_index != 240;
         UPDATE llm_calls SET input_tokens = NULL WHERE provider_call_index = 240;
         UPDATE llm_calls SET status = 'cancelled' WHERE provider_call_index = 242;
         UPDATE llm_calls SET model_hash = 'beta' WHERE provider_call_index = 244;
         UPDATE llm_calls SET call_id = 'cursor-inference-246' WHERE provider_call_index = 246;
         UPDATE llm_calls SET conversation_id = 'thread-b' WHERE provider_call_index = 248;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for (metric, expected) in [
        (CallMetric::Tokens, 238),
        (CallMetric::CacheHit, 238),
        (CallMetric::Cost, 238),
        (CallMetric::TokensMissing, 240),
        (CallMetric::CacheHitMissing, 240),
        (CallMetric::CostMissing, 240),
    ] {
        let filter = CallFilter {
            metric: Some(metric),
            source: Some("cursor_editor"),
            status: Some("completed"),
            search: "THREAD-A",
            search_mode: crate::store::CallSearchMode::Text,
            routes: &["cursor_inference".into()],
            model_ids: &["alpha".into()],
            range: Some(1238..1250),
        };
        check_export(&store, filter, &[format!("cursor-editor-{expected}")]).await;
    }
}
