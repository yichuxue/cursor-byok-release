use crate::store::{CallFilter, CallMetric, Store};

async fn page_ids(store: &Store, filter: CallFilter<'_>, count: i64) -> Vec<String> {
    let mut ids = Vec::new();
    let last = (count.max(1) - 1) / 2 + 1;
    for page in 1..=last {
        let requested = if page == last { 999 } else { page };
        let result = store.call_page(requested, 2, filter.clone()).await.unwrap();
        assert_eq!((result.total, result.page), (count, page));
        assert_eq!(result.calls.len() as i64, (count - ids.len() as i64).min(2));
        ids.extend(result.calls.into_iter().map(|call| call.call_id));
    }
    ids
}

#[tokio::test]
async fn metric_pages_match_overview_and_partition_partial_or_invalid_usage() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("metrics.db").display());
    let store = Store::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "WITH samples(id, at_ms, kind, input, output, reads, writes, reported, price) AS (VALUES
            ('zero', 1, 'openai-chat', 0, 0, 0, 0, NULL, 1),
            ('separate', 2, 'anthropic', 2, 1, 10, 3, -1, 2),
            ('excess', 3, 'openai-chat', 2, -1, 3, NULL, -1, 1),
            ('unknown', 4, 'openai-chat', NULL, NULL, NULL, NULL, NULL, NULL),
            ('read-only', 5, 'anthropic', NULL, NULL, 4, -1, NULL, 2),
            ('write-only', 6, 'anthropic', NULL, NULL, -1, 0, -1, NULL),
            ('negative-input', 7, 'anthropic', -1, -1, 2, NULL, -1, 1),
            ('negative-output', 8, 'openai-chat', 1, -1, 0, NULL, -1, 1),
            ('total-only', 9, 'openai-chat', NULL, NULL, NULL, NULL, 0, NULL),
            ('output-only', 10, 'openai-chat', -1, 0, NULL, NULL, -1, 1),
            ('negative-cache', 11, 'openai-chat', 3, -1, -1, 1, -1, 1),
            ('unpriced', 12, 'openai-chat', 3, 4, 1, NULL, NULL, NULL),
            ('no-cache', 13, 'openai-chat', 3, 1, NULL, NULL, NULL, 1),
            ('free', 14, 'openai-chat', 3, 1, 1, 1, NULL, 0)
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, input_tokens, output_tokens, cache_read_tokens,
            cache_write_tokens, total_tokens, input_per_million, output_per_million,
            cache_read_per_million, cache_write_per_million
         ) SELECT id, id, id, 0, 'selected', kind, '', kind, '', 'shared', 'shared',
                  CASE WHEN id = 'read-only' THEN 'cancelled' ELSE 'completed' END, at_ms,
                  1, 0, 0, input, output, reads, writes, reported, price, price, price, price
           FROM samples;
         INSERT INTO cursor_run_traces(request_id, route, model_id, status, received_at_ms)
         VALUES ('official', 'cursor_official', 'shared', 'completed', 15),
                ('ignored', 'local_byok', 'shared', 'completed', 15);",
    )
    .execute(store.pool())
    .await
    .unwrap();

    let tokens = [
        "free",
        "no-cache",
        "unpriced",
        "output-only",
        "total-only",
        "negative-output",
        "write-only",
        "read-only",
        "separate",
        "zero",
    ];
    let hits = ["free", "unpriced", "negative-output", "separate", "zero"];
    let priced = ["free", "no-cache", "separate", "zero"];
    let metrics = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(metrics.llm_calls, 15);
    let page = store.call_page(1, 20, CallFilter::default()).await.unwrap();
    for (id, price) in [
        ("cursor:official", None),
        ("unpriced", None),
        ("free", Some(0.0)),
        ("no-cache", Some(1.0)),
        ("negative-output", Some(1.0)),
        ("separate", Some(2.0)),
    ] {
        let call = page.calls.iter().find(|call| call.call_id == id).unwrap();
        assert_eq!(
            [
                call.input_per_million,
                call.output_per_million,
                call.cache_read_per_million,
                call.cache_write_per_million,
            ],
            [price; 4],
            "{id}"
        );
    }
    for (id, fresh, read, write) in [
        ("cursor:official", None, None, None),
        ("zero", Some(0), Some(0), Some(0)),
        ("free", Some(1), Some(1), Some(1)),
        ("separate", Some(2), Some(10), Some(3)),
        ("read-only", None, Some(4), None),
        ("write-only", None, None, Some(0)),
        ("excess", None, None, None),
        ("negative-cache", None, None, None),
    ] {
        let call = page.calls.iter().find(|call| call.call_id == id).unwrap();
        assert_eq!(call.fresh_input_tokens, fresh, "{id}");
        assert_eq!(call.cache_read_tokens, read, "{id}");
        assert_eq!(call.cache_write_tokens, write, "{id}");
    }
    let all = page_ids(&store, CallFilter::default(), metrics.llm_calls).await;
    assert_eq!(all[0], "cursor:official");
    for (known, missing, count, expected) in [
        (
            CallMetric::Tokens,
            CallMetric::TokensMissing,
            metrics.measured_calls,
            tokens.as_slice(),
        ),
        (
            CallMetric::CacheHit,
            CallMetric::CacheHitMissing,
            metrics.cache_hit_calls,
            hits.as_slice(),
        ),
        (
            CallMetric::Cost,
            CallMetric::CostMissing,
            metrics.llm_calls - metrics.unknown_cost_calls,
            priced.as_slice(),
        ),
    ] {
        let filter = |metric| CallFilter {
            metric: Some(metric),
            ..Default::default()
        };
        let measured = page_ids(&store, filter(known), count).await;
        assert_eq!(measured, expected, "{known:?}");
        let excluded = page_ids(&store, filter(missing), metrics.llm_calls - count).await;
        for (metric, expected) in [(known, &measured), (missing, &excluded)] {
            for end in [15, 16] {
                let ranged = CallFilter {
                    range: Some(1..end),
                    ..filter(metric)
                };
                let ids = expected
                    .iter()
                    .filter(|id| end == 16 || *id != "cursor:official")
                    .cloned()
                    .collect::<Vec<_>>();
                assert_eq!(page_ids(&store, ranged, ids.len() as i64).await, ids);
            }
        }
        let complement = all
            .iter()
            .filter(|id| !expected.contains(&id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(excluded, complement, "{missing:?}");

        let official = |metric| CallFilter {
            source: Some("cursor_official"),
            ..filter(metric)
        };
        assert!(page_ids(&store, official(known), 0).await.is_empty());
        assert_eq!(
            page_ids(&store, official(missing), 1).await,
            ["cursor:official"]
        );
        let selected = CallFilter {
            model_ids: &["selected".into()],
            range: Some(1..16),
            ..filter(missing)
        };
        let selected_ids = page_ids(&store, selected, metrics.llm_calls - count - 1).await;
        assert_eq!(selected_ids, excluded[1..], "{missing:?}");
    }
}
