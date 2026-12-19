mod backups;
mod calls;
mod cancel;
mod channels;
mod cursor_app;
mod diagnostics;
mod entry;
mod export;
mod gemini;
mod overview;
mod pricing;
mod startup;
mod storage;

use std::{future::pending, path::Path, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    http::header::CONTENT_TYPE,
    response::Redirect,
    routing::{get, post},
};
use cursor_server::store::Credentials;
use serde_json::json;
use tempfile::TempDir;
use tokio::{net::TcpListener, sync::mpsc, time::timeout};

use crate::{CallQuery, CallRow, ChannelDraft, ChannelRow, runtime::Runtime};

const CREDENTIALS_DIR: &str = "test-credentials";

pub(crate) fn credentials(data_dir: &Path) -> cursor_server::Result<Credentials> {
    let root = data_dir.join(CREDENTIALS_DIR);
    let mut private = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
    private
        .recursive(true)
        .create(&root)
        .map_err(|_| cursor_server::Error::CredentialsUnavailable)?;
    Ok(Credentials::provision(root))
}

const RESPONSE: &str = concat!(
    "data: {\"model\":\"fixture-v2\",\"choices\":[{\"delta\":{\"content\":\"1 2 3\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":18,\"completion_tokens\":5,",
    "\"total_tokens\":23,\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n\n",
    "data: [DONE]\n\n",
);

async fn provider(stall: bool) -> (String, mpsc::UnboundedReceiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (received, requests) = mpsc::unbounded_channel();
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "local-chat"}, {"id": "unselected"}]})) }),
        )
        .route(
            "/v1/chat/completions",
            post(move || async move {
                received.send(()).unwrap();
                if stall {
                    pending::<()>().await;
                }
                ([(CONTENT_TYPE, "text/event-stream")], RESPONSE)
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{address}"), requests)
}

fn unopened_fixture(directory: &TempDir) -> Arc<Runtime> {
    Arc::new(Runtime::new(
        crate::DataDirectory::Local(directory.path().to_path_buf()),
        "2.0.3".into(),
    ))
}

async fn desktop(directory: &TempDir) -> Arc<Runtime> {
    let runtime = unopened_fixture(directory);
    runtime.start().await.unwrap();
    runtime
}

fn call_query() -> CallQuery {
    CallQuery {
        page: 1,
        page_size: 20,
        status: "all".into(),
        source: None,
        metric: None,
        search: String::new(),
        search_mode: None,
        routes: Vec::new(),
        scope: None,
    }
}

async fn recorded_calls(runtime: &Runtime) -> Vec<CallRow> {
    let page = runtime.call_page(call_query()).await.unwrap();
    assert_eq!(page.page, 1);
    assert_eq!(page.total, page.calls.len() as i64);
    page.calls
}

#[test]
fn exact_call_search_preserves_the_literal_id_and_rejects_ambiguous_queries() {
    use cursor_server::store::CallSearchMode;

    let mut query = call_query();
    query.search = " Agent Review ".into();
    query.routes = vec!["agent_review".into()];
    assert_eq!(query.filter().unwrap().search_mode, CallSearchMode::Text);
    for (name, expected) in [
        ("call_id", CallSearchMode::CallId),
        ("session_id", CallSearchMode::SessionId),
    ] {
        query.search_mode = Some(name.into());
        query.search = "  Test.Σ_%  ".into();
        query.routes = vec!["agent_review".into()];
        assert_eq!(query.filter().err().as_deref(), Some("invalid call search"));
        query.routes.clear();
        let filter = query.filter().unwrap();
        assert_eq!(filter.search_mode, expected);
        assert_eq!(filter.search, "  Test.Σ_%  ");
        for blank in ["", "   ", "\t\n", "\u{3000}"] {
            query.search = blank.into();
            assert_eq!(query.filter().err().as_deref(), Some("invalid call search"));
        }
    }
    query.search = "valid".into();
    for invalid in ["", "text", "callId", "CALL_ID", "session_id ", "unknown"] {
        query.search_mode = Some(invalid.into());
        assert_eq!(query.filter().err().as_deref(), Some("invalid call search"));
    }
}

#[test]
fn call_metric_is_optional_and_independent_of_scope_and_source() {
    use cursor_server::store::CallMetric;

    assert_eq!(call_query().filter().unwrap().metric, None);
    for (name, metric) in [
        ("tokens", CallMetric::Tokens),
        ("cache_hit", CallMetric::CacheHit),
        ("cost", CallMetric::Cost),
        ("tokens_missing", CallMetric::TokensMissing),
        ("cache_hit_missing", CallMetric::CacheHitMissing),
        ("cost_missing", CallMetric::CostMissing),
    ] {
        let query = CallQuery {
            source: Some("model_test".into()),
            metric: Some(name.into()),
            scope: Some(crate::calls::CallScope {
                start_ms: Some(10),
                end_ms: Some(20),
                model_ids: vec!["alpha".into()],
            }),
            ..call_query()
        };
        let filter = query.filter().unwrap();
        assert_eq!(filter.metric, Some(metric));
        assert_eq!(filter.source, Some("model_test"));
        assert_eq!(filter.range, Some(10..20));
        assert_eq!(filter.model_ids, ["alpha"]);
    }
}

fn draft(base_url: &str, name: &str) -> ChannelDraft {
    ChannelDraft {
        id: String::new(),
        revision: String::new(),
        name: name.into(),
        protocol: "openai-chat".into(),
        base_url: base_url.into(),
        api_key: "fixture-only".into(),
        use_full_url: false,
    }
}

fn edit(channel: &ChannelRow) -> ChannelDraft {
    ChannelDraft {
        id: channel.id.clone(),
        revision: channel.revision.clone(),
        name: channel.name.clone(),
        base_url: channel.base_url.clone(),
        protocol: channel.protocol.clone(),
        api_key: String::new(),
        use_full_url: channel.use_full_url,
    }
}

#[tokio::test]
async fn model_order_never_sets_or_changes_the_default() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = provider(false).await;
    let mut responses = draft(&url, "zeta");
    responses.protocol = "openai-responses".into();
    runtime
        .save_channel(responses, vec!["zeta".into()])
        .await
        .unwrap();
    let first = runtime.snapshot().await.unwrap().models.remove(0);
    assert_eq!(first.protocol, "openai-responses");
    assert!(!first.is_default);
    runtime.set_default(first.id.clone()).await.unwrap();
    let mut anthropic = draft(&url, "alpha");
    anthropic.protocol = "anthropic".into();
    runtime
        .save_channel(anthropic, vec!["alpha".into()])
        .await
        .unwrap();
    let appended = runtime.snapshot().await.unwrap().models;
    assert_eq!(appended.len(), 2);
    assert_eq!(appended[0].id, first.id);
    assert!(appended[0].is_default);
    assert_eq!(appended[1].model, "alpha");
    runtime
        .reorder_models(
            vec![first.id.clone(), appended[1].id.clone()],
            vec![appended[1].id.clone(), first.id.clone()],
        )
        .await
        .unwrap();
    let models = runtime.snapshot().await.unwrap().models;
    assert_eq!(models[0].protocol, "anthropic");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].model, "alpha");
    assert!(!models[0].is_default);
    assert_eq!(models[1].id, first.id);
    assert!(models[1].is_default);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn reselecting_a_disabled_channel_model_keeps_its_identity_and_default() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into(), "beta".into()])
        .await
        .unwrap();

    let initial = runtime.snapshot().await.unwrap();
    let alpha = initial
        .models
        .iter()
        .find(|model| model.model == "alpha")
        .unwrap();
    let beta = initial
        .models
        .iter()
        .find(|model| model.model == "beta")
        .unwrap();
    let alpha_id = alpha.id.clone();
    let beta_id = beta.id.clone();
    let channel = initial.channels.first().unwrap();
    let channel_id = channel.id.clone();
    runtime.set_default(beta_id.clone()).await.unwrap();

    let channel = runtime.snapshot().await.unwrap().channels.remove(0);
    runtime
        .save_channel(edit(&channel), vec!["beta".into()])
        .await
        .unwrap();
    let disabled = runtime.snapshot().await.unwrap();
    assert_eq!(disabled.models.len(), 1);
    assert_eq!(disabled.models[0].id, beta_id);
    assert!(disabled.models[0].is_default);
    assert_eq!(disabled.channels[0].id, channel_id);
    let catalog = &disabled.channels[0].models;
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog[0].id, alpha_id);
    assert!(!catalog[0].selected);
    assert_eq!(catalog[1].id, beta_id);
    assert!(catalog[1].selected);

    runtime
        .save_channel(
            edit(&disabled.channels[0]),
            vec!["alpha".into(), "beta".into()],
        )
        .await
        .unwrap();

    let reselected = runtime.snapshot().await.unwrap();
    let reselected_alpha = reselected
        .models
        .iter()
        .find(|model| model.model == "alpha")
        .unwrap();
    let reselected_beta = reselected
        .models
        .iter()
        .find(|model| model.model == "beta")
        .unwrap();
    assert_eq!(reselected_alpha.id, alpha_id);
    assert_eq!(reselected_beta.id, beta_id);
    assert!(!reselected_alpha.is_default);
    assert!(reselected_beta.is_default);
    assert_eq!(reselected.channels[0].models, initial.channels[0].models);
    assert!(recorded_calls(&runtime).await.is_empty());
    assert_eq!(reselected.call_count, 0);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn same_name_models_keep_distinct_labels_when_the_default_changes() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = provider(false).await;
    for account in ["north", "south"] {
        let mut input = draft(&url, "Shared channel");
        input.api_key = format!("fixture-only-{account}");
        runtime
            .save_channel(input, vec!["shared-model".into()])
            .await
            .unwrap();
    }
    let initial = runtime.snapshot().await.unwrap().models;
    assert_eq!(initial.len(), 2);
    assert_ne!(initial[0].id, initial[1].id);
    assert_ne!(initial[0].channel_id, initial[1].channel_id);
    assert_ne!(initial[0].name, initial[1].name);
    for row in &initial {
        assert_eq!(row.model, "shared-model");
        assert!(row.name.contains("shared-model"));
        assert!(!row.is_default);
    }
    for selected in &initial {
        runtime.set_default(selected.id.clone()).await.unwrap();
        let snapshot = runtime.snapshot().await.unwrap();
        assert!(recorded_calls(&runtime).await.is_empty());
        assert_eq!(snapshot.models.len(), initial.len());
        for original in &initial {
            let row = snapshot
                .models
                .iter()
                .find(|row| row.id == original.id)
                .unwrap();
            assert_eq!(row.name, original.name);
            assert_eq!(row.model, original.model);
            assert_eq!(row.is_default, original.id == selected.id);
        }
    }
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn only_explicit_tests_send_requests_and_usage_survives_restart() {
    timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let (url, mut requests) = provider(false).await;
        let runtime = desktop(&directory).await;
        assert!(runtime.snapshot().await.unwrap().models.is_empty());
        runtime
            .save_channel(draft(&url, "Local"), vec!["alpha".into(), "beta".into()])
            .await
            .unwrap();
        let saved = runtime.snapshot().await.unwrap();
        assert_eq!(saved.models.len(), 2);
        let second = saved.models.iter().find(|row| row.model == "beta").unwrap();
        runtime.set_default(second.id.clone()).await.unwrap();
        assert!(requests.is_empty());
        assert!(recorded_calls(&runtime).await.is_empty());
        assert!(
            runtime
                .call_attempts("missing-call".into())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(recorded_calls(&runtime).await.is_empty());
        assert_eq!(saved.call_count, 0);
        assert_eq!(saved.trace_count, 0);

        let settings = runtime.snapshot().await.unwrap();
        let default = settings.models.iter().find(|row| row.is_default).unwrap();
        assert_eq!(default.id, second.id);
        runtime.test_model(default, true).await.unwrap();
        assert_eq!(requests.try_recv(), Ok(()));
        let tested = runtime.snapshot().await.unwrap();
        assert_eq!(tested.call_count, 1);
        let calls = recorded_calls(&runtime).await;
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.model, "beta");
        assert_eq!(call.response_model_id.as_deref(), Some("fixture-v2"));
        assert_eq!(call.destination.as_deref(), url.strip_prefix("http://"));
        assert_eq!(call.protocol, "openai-chat");
        assert_eq!(call.http_status, Some(200));
        assert!(
            call.ttft_ms
                .is_some_and(|ms| (0..=call.duration_ms).contains(&ms))
        );
        assert_eq!(call.route, "model_test");
        assert!(call.conversation_id.is_empty());
        assert_eq!(call.status, "completed");
        assert_eq!(call.input_tokens, 18);
        assert_eq!(call.fresh_input_tokens, Some(14));
        assert_eq!(call.cache_read_tokens, Some(4));
        assert_eq!(call.cache_write_tokens, None);
        assert_eq!(call.output_tokens, 5);
        let attempts = runtime.call_attempts(call.id.clone()).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.number, 1);
        assert_eq!(attempt.status, "completed");
        assert_eq!(attempt.send_state, "response_received");
        assert_eq!(attempt.destination, call.destination);
        assert_eq!(attempt.protocol, "openai-chat");
        assert_eq!(attempt.model_id, "beta");
        assert_eq!(attempt.response_model_id.as_deref(), Some("fixture-v2"));
        assert_eq!(attempt.finish_reason.as_deref(), Some("stop"));
        assert!(attempt.ttfb_ms.is_some_and(|elapsed| elapsed >= 0));
        assert!(attempt.ttft_ms.is_some_and(|elapsed| elapsed >= 0));
        assert_eq!(attempt.http_status, Some(200));
        assert_eq!(attempt.error_kind, None);
        assert_eq!(attempt.input_tokens, Some(18));
        assert_eq!(attempt.fresh_input_tokens, Some(14));
        assert_eq!(attempt.output_tokens, Some(5));
        assert_eq!(attempt.cache_read_tokens, Some(4));
        assert_eq!(attempt.cache_write_tokens, None);
        assert_eq!(attempt.reasoning_tokens, None);
        assert_eq!(attempt.input_per_million, Some(5.0));
        assert_eq!(attempt.output_per_million, Some(25.0));
        assert_eq!(attempt.cache_read_per_million, Some(0.5));
        assert_eq!(attempt.cache_write_per_million, Some(6.25));
        assert_eq!(attempt.estimated_cost_usd, Some(call.estimated_cost_usd));
        let created = attempt.created_at_ms.unwrap();
        let started = attempt.started_at_ms.unwrap();
        let response = attempt.response_at_ms.unwrap();
        let first_event = attempt.first_event_at_ms.unwrap();
        let first_text = attempt.first_text_at_ms.unwrap();
        let finished = attempt.finished_at_ms.unwrap();
        assert!((call.created_ms..=finished).contains(&created));
        assert!([started, response, first_event, first_text, finished].is_sorted());
        assert_eq!(attempt.duration_ms, Some(finished - created));
        assert_eq!(attempt.ttfb_ms, Some(response - started));
        assert_eq!(attempt.ttft_ms, Some(first_text - started));
        assert!(requests.is_empty());
        runtime
            .gateway()
            .await
            .unwrap()
            .control()
            .set_pricing_settings(cursor_server::store::TokenPricingSettings {
                input_per_million: 0.0,
                output_per_million: 0.0,
                cache_read_per_million: 0.0,
                cache_write_per_million: 0.0,
            })
            .await
            .unwrap();
        runtime.shutdown().await;
        assert!(runtime.snapshot().await.is_err());
        assert!(runtime.call_page(call_query()).await.is_err());
        assert!(runtime.call_attempts(call.id.clone()).await.is_err());

        let reopened = desktop(&directory).await;
        let restored = reopened.snapshot().await.unwrap();
        assert_eq!(restored.models.len(), 2);
        for row in restored.models {
            assert_eq!(row.is_default, row.id == second.id);
        }
        assert_eq!(restored.call_count, 1);
        let restored_calls = recorded_calls(&reopened).await;
        let restored_call = &restored_calls[0];
        assert_eq!(restored_call.id, call.id);
        assert_eq!(restored_call.response_model_id, call.response_model_id);
        assert_eq!(restored_call.destination, call.destination);
        assert_eq!(restored_call.ttft_ms, call.ttft_ms);
        assert_eq!(restored_call.http_status, call.http_status);
        assert_eq!(restored_call.fresh_input_tokens, call.fresh_input_tokens);
        assert_eq!(restored_call.cache_read_tokens, call.cache_read_tokens);
        assert_eq!(restored_call.cache_write_tokens, call.cache_write_tokens);
        let restored_attempts = reopened.call_attempts(call.id.clone()).await.unwrap();
        assert_eq!(restored_attempts.len(), 1);
        assert_eq!(restored_attempts[0].id, attempt.id);
        assert_eq!(restored_attempts[0].status, "completed");
        assert_eq!(restored_attempts[0].destination, attempt.destination);
        assert_eq!(restored_attempts[0].protocol, attempt.protocol);
        assert_eq!(restored_attempts[0].model_id, attempt.model_id);
        assert_eq!(
            restored_attempts[0].response_model_id,
            attempt.response_model_id
        );
        assert_eq!(restored_attempts[0].finish_reason, attempt.finish_reason);
        assert_eq!(restored_attempts[0].ttfb_ms, attempt.ttfb_ms);
        assert_eq!(restored_attempts[0].ttft_ms, attempt.ttft_ms);
        assert_eq!(restored_attempts[0].created_at_ms, attempt.created_at_ms);
        assert_eq!(restored_attempts[0].started_at_ms, attempt.started_at_ms);
        assert_eq!(restored_attempts[0].response_at_ms, attempt.response_at_ms);
        assert_eq!(
            restored_attempts[0].first_event_at_ms,
            attempt.first_event_at_ms
        );
        assert_eq!(
            restored_attempts[0].first_text_at_ms,
            attempt.first_text_at_ms
        );
        assert_eq!(restored_attempts[0].finished_at_ms, attempt.finished_at_ms);
        assert_eq!(restored_attempts[0].http_status, attempt.http_status);
        assert_eq!(
            restored_attempts[0].input_per_million,
            attempt.input_per_million
        );
        assert_eq!(
            restored_attempts[0].estimated_cost_usd,
            attempt.estimated_cost_usd
        );
        let usage = reopened
            .overview(call.created_ms, call.created_ms + 1, vec![])
            .await
            .unwrap();
        assert_eq!(usage.requests, 1);
        assert_eq!(usage.input_tokens, 14);
        assert_eq!(usage.output_tokens, 5);
        assert_eq!(usage.cached_tokens, 4);
        assert_eq!(usage.unknown_cost_calls, 0);
        assert!((usage.cost - 0.000197).abs() < 1e-12);
        assert!((usage.cache_cost - 0.000002).abs() < 1e-12);
        assert!((usage.saved_cost - 0.000018).abs() < 1e-12);
        assert!(requests.is_empty());
        reopened.shutdown().await;
    })
    .await
    .expect("local model test or restart timed out");
}

#[tokio::test]
async fn overview_filters_both_charts_but_only_limits_the_trend_to_the_selected_range() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into(), "beta".into()])
        .await
        .unwrap();
    let models = runtime.snapshot().await.unwrap().models;
    let selected = vec![models[0].id.clone()];
    for model in &models {
        runtime.test_model(model, false).await.unwrap();
        assert_eq!(requests.try_recv(), Ok(()));
    }

    let query = |page| CallQuery {
        page,
        page_size: 1,
        ..call_query()
    };
    let first = runtime.call_page(query(1)).await.unwrap();
    let last = runtime.call_page(query(3)).await.unwrap();
    assert_eq!((first.page, first.total, first.calls.len()), (1, 2, 1));
    assert_eq!((last.page, last.total, last.calls.len()), (2, 2, 1));
    assert_ne!(first.calls[0].id, last.calls[0].id);
    assert!(first.calls[0].created_ms >= last.calls[0].created_ms);
    for (source, expected) in [
        ("model_test", 2),
        ("cursor_editor", 0),
        ("cursor_official", 0),
    ] {
        let filtered = runtime
            .call_page(CallQuery {
                source: Some(source.into()),
                ..call_query()
            })
            .await
            .unwrap();
        assert_eq!(filtered.total, expected, "{source}");
    }
    let start = last.calls[0].created_ms;
    let end = start + 3_600_000;
    let usage = runtime
        .overview(start, end, selected.clone())
        .await
        .unwrap();
    let scoped = |start_ms, end_ms| CallQuery {
        scope: Some(crate::calls::CallScope {
            start_ms: Some(start_ms),
            end_ms: Some(end_ms),
            model_ids: selected.clone(),
        }),
        ..call_query()
    };
    let matching = runtime.call_page(scoped(start, end)).await.unwrap();
    assert_eq!(matching.total, usage.requests);
    assert_eq!(matching.calls[0].model, models[0].model);
    assert_eq!(matching.calls[0].estimated_cost_usd, usage.cost);
    let earlier = runtime.call_page(scoped(start - 1, start)).await.unwrap();
    assert_eq!(earlier.total, 0);
    assert!(runtime.call_page(scoped(end, start)).await.is_err());
    assert_eq!(usage.requests, 1);
    assert_eq!(usage.successful, 1);
    assert_eq!(usage.failed, 0);
    assert_eq!((usage.input_calls, usage.output_calls), (1, 1));
    assert_eq!((usage.cache_read_calls, usage.cache_write_calls), (1, 0));
    assert_eq!(usage.cache_hit_calls, 1);
    assert_eq!(usage.cache_hit_rate, Some(4.0 / 18.0));
    assert_eq!(usage.granularity, "minute");
    let first = &usage.series[0];
    assert_eq!(first.start_ms, start / 60_000 * 60_000);
    assert_eq!(first.input_tokens, 14);
    assert_eq!(first.cached_tokens, 4);
    assert_eq!(first.cache_write_tokens, 0);
    assert_eq!(first.output_tokens, 5);
    assert!((usage.cost - 0.000197).abs() < 1e-12);
    assert!((usage.cache_cost - 0.000002).abs() < 1e-12);
    assert!((usage.saved_cost - 0.000018).abs() < 1e-12);
    assert_eq!(usage.calendar.len(), 365);
    let day = usage
        .calendar
        .iter()
        .find(|day| day.total_tokens != 0)
        .unwrap();
    assert_eq!(day.start_ms, start / 86_400_000 * 86_400_000);
    assert_eq!(day.total_tokens, 23);
    assert_eq!(day.measured_calls, 1);
    assert_eq!(day.unknown_total_calls, 0);

    let before = runtime
        .overview(start - 86_400_000, start, selected)
        .await
        .unwrap();
    assert_eq!(before.granularity, "hour");
    assert_eq!(before.requests, 0);
    assert_eq!(before.cache_hit_calls, 0);
    assert_eq!(before.cache_hit_rate, None);
    assert_eq!(before.unknown_cost_calls, 0);
    assert_eq!(before.cost, 0.0);
    assert_eq!(
        before
            .calendar
            .iter()
            .map(|day| day.total_tokens)
            .sum::<i64>(),
        23
    );

    let all = runtime
        .overview(start, start + 365 * 86_400_000, vec![])
        .await
        .unwrap();
    assert_eq!(all.granularity, "day");
    assert_eq!(all.requests, 2);
    assert_eq!(all.cache_hit_calls, 2);
    assert_eq!(all.cache_hit_rate, Some(4.0 / 18.0));
    assert_eq!(
        all.series.iter().map(|day| day.input_tokens).sum::<i64>(),
        28
    );
    assert_eq!(
        all.calendar.iter().map(|day| day.total_tokens).sum::<i64>(),
        46
    );
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn overview_rejects_invalid_or_excessive_time_ranges() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    for (start, end) in [(-1, 1), (1, 1), (2, 1), (0, 365 * 86_400_000 + 1)] {
        assert!(runtime.overview(start, end, vec![]).await.is_err());
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn shutdown_cancels_an_in_flight_test_before_closing_storage() {
    timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let (url, mut requests) = provider(true).await;
        let runtime = desktop(&directory).await;
        runtime
            .save_channel(draft(&url, "Local"), vec!["slow".into()])
            .await
            .unwrap();
        let model = runtime.snapshot().await.unwrap().models.remove(0);
        let (result, ()) = tokio::join!(runtime.test_model(&model, false), async {
            requests.recv().await.unwrap();
            let active = runtime.snapshot().await.unwrap();
            let duplicate = runtime.test_model(&active.models[0], false).await;
            assert!(duplicate.is_err());
            runtime.shutdown().await;
        });
        assert!(result.is_err());
        assert!(runtime.snapshot().await.is_err());

        let reopened = desktop(&directory).await;
        let calls = recorded_calls(&reopened).await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, "cancelled");
        assert!(requests.is_empty());
        reopened.shutdown().await;
    })
    .await
    .expect("shutdown did not cancel the pending request");
}

#[tokio::test]
async fn a_test_does_not_follow_a_supplier_redirect() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (other, requests) = provider(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move || async move { Redirect::temporary(&format!("{other}/v1/chat/completions")) }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    runtime
        .save_channel(draft(&base_url, "Local"), vec!["alpha".into()])
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    let receipt = runtime.test_model(&model, false).await.unwrap();
    assert_eq!(receipt.status, "failed");
    assert_eq!(receipt.issue.as_deref(), Some("model test failed"));
    assert_eq!(receipt.metrics, None);
    assert!(requests.is_empty());
    let log = recorded_calls(&runtime).await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].id, receipt.call_id);
    assert_eq!(log[0].status, "error");
    runtime.shutdown().await;
}
