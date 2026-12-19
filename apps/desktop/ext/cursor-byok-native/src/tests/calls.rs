use axum::{
    Router,
    http::{StatusCode, header::CONTENT_TYPE},
    routing::post,
};
use cursor_server::{
    model::{
        NewLlmCall, ProviderType,
        SelectionReason::{CommitSetting, InvocationModel, RunBinding},
    },
    store::{Store, TokenPricingSettings},
};
use tokio::net::TcpListener;

use super::{call_query, credentials, desktop, draft, edit, provider, recorded_calls};
use crate::{ChannelDraft, ModelLimits, ModelTestMetrics, ModelTestReceipt};

pub(super) fn completed_test(receipt: ModelTestReceipt) -> String {
    let ModelTestReceipt {
        call_id,
        status,
        metrics,
        issue,
    } = receipt;
    assert_eq!(status, "ok");
    assert!(!call_id.is_empty());
    assert!(issue.is_none());
    let ModelTestMetrics {
        duration_ms,
        first_valid_response_ms,
        output_tokens,
        tokens_estimated: _,
        tokens_per_second,
    } = metrics.expect("successful test must return metrics");
    assert!(first_valid_response_ms.is_some_and(|first| (0..=duration_ms).contains(&first)));
    assert!(output_tokens.parse::<u64>().is_ok_and(|count| count > 0));
    assert_eq!(tokens_per_second.is_some(), duration_ms > 0);
    assert!(tokens_per_second.is_none_or(|rate| rate.is_finite() && rate > 0.0));
    call_id
}

pub(super) fn cancelled_test(receipt: ModelTestReceipt) -> String {
    assert_eq!(receipt.status, "cancelled");
    assert!(!receipt.call_id.is_empty());
    assert!(receipt.metrics.is_none());
    assert!(receipt.issue.is_none());
    receipt.call_id
}

async fn seed_store(directory: &tempfile::TempDir) -> cursor_server::Result<Store> {
    let database = directory.path().join("cursor-byok.db");
    Store::connect_with_credentials(
        &format!("sqlite://{}", database.display()),
        credentials(directory.path())?,
    )
    .await
}

fn call(id: &str) -> NewLlmCall {
    NewLlmCall {
        call_id: id.into(),
        run_id: id.into(),
        conversation_id: id.into(),
        provider_call_index: 0,
        selection_reason: None,
        model_hash: id.into(),
        provider_type: ProviderType::OpenAiResponses,
        provider_url: String::new(),
        request_type: ProviderType::OpenAiResponses,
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
async fn exact_history_search_distinguishes_call_and_session_ids() -> cursor_server::Result<()> {
    let directory = tempfile::tempdir().unwrap();
    let store = seed_store(&directory).await?;
    for (id, session) in [
        ("Call-A", "Session-A"),
        ("Call-A0", "Session-A0"),
        ("call-a", "session-a"),
        (" Call-A ", " Session-A "),
        ("\u{85}Call-A\u{feff}", "\u{85}Session-A\u{feff}"),
        ("Call-B", "Session-A"),
        ("Session-A", "Call-A"),
    ] {
        store
            .start_llm_call(&NewLlmCall {
                conversation_id: session.into(),
                model_id: "shared".into(),
                ..call(id)
            })
            .await?;
    }
    store.close().await;

    let runtime = desktop(&directory).await;
    for (mode, search, expected) in [
        ("call_id", "Call-A", &["Call-A"][..]),
        ("call_id", "call-a", &["call-a"]),
        ("call_id", " Call-A ", &[" Call-A "]),
        ("call_id", "\u{85}Call-A\u{feff}", &["\u{85}Call-A\u{feff}"]),
        ("call_id", "Call-", &[]),
        ("call_id", "shared", &[]),
        ("session_id", "Session-A", &["Call-A", "Call-B"]),
        ("session_id", "session-a", &["call-a"]),
        ("session_id", " Session-A ", &[" Call-A "]),
        (
            "session_id",
            "\u{85}Session-A\u{feff}",
            &["\u{85}Call-A\u{feff}"],
        ),
        ("session_id", "Call-A", &["Session-A"]),
        ("session_id", "Session-", &[]),
    ] {
        let mut query = call_query();
        query.search_mode = Some(mode.into());
        query.search = search.into();
        let page = runtime.call_page(query).await.unwrap();
        assert_eq!(page.total, expected.len() as i64, "{mode} {search:?}");
        let mut ids: Vec<_> = page.calls.iter().map(|row| row.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, expected, "{mode} {search:?}");
    }
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn history_keeps_call_rates_without_attempts_after_repricing() -> cursor_server::Result<()> {
    let directory = tempfile::tempdir().unwrap();
    let store = seed_store(&directory).await?;
    store
        .set_pricing_settings(TokenPricingSettings {
            input_per_million: 0.0,
            output_per_million: 7.5,
            cache_read_per_million: 0.25,
            cache_write_per_million: 1.75,
        })
        .await?;
    store.start_llm_call(&call("original")).await?;
    store
        .set_pricing_settings(TokenPricingSettings::default())
        .await?;
    store.close().await;

    let runtime = desktop(&directory).await;
    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 1);
    let row = &calls[0];
    assert_eq!(row.id, "original");
    assert_eq!(row.estimated_cost_usd, -1.0);
    assert_eq!(row.input_per_million, Some(0.0));
    assert_eq!(row.output_per_million, Some(7.5));
    assert_eq!(row.cache_read_per_million, Some(0.25));
    assert_eq!(row.cache_write_per_million, Some(1.75));
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn reported_total_survives_missing_output_in_history_and_overview() -> Result<(), String> {
    const DAY_MS: i64 = 86_400_000;
    const RESPONSE: &str = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"1 2 3\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"total_tokens\":135,",
        "\"prompt_tokens_details\":{\"cached_tokens\":80}}}\n\n",
        "data: [DONE]\n\n",
    );
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/v1/chat/completions",
        post(|| async { ([(CONTENT_TYPE, "text/event-stream")], RESPONSE) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await?;
    let model = runtime.snapshot().await?.models.remove(0);
    let receipt = runtime.test_model(&model, false).await?;
    server.abort();
    let metrics = receipt.metrics.as_ref().unwrap();
    assert!(metrics.tokens_estimated);
    assert_eq!(metrics.output_tokens, "3");
    let call_id = completed_test(receipt);

    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 1);
    let row = &calls[0];
    assert!(row.id == call_id);
    assert_eq!(row.total_tokens, Some(135));
    assert_eq!((row.input_tokens, row.output_tokens), (120, -1));
    assert_eq!(row.fresh_input_tokens, Some(40));
    assert_eq!(row.cache_read_tokens, Some(80));
    assert_eq!(row.cache_write_tokens, None);
    let attempts = runtime.call_attempts(row.id.clone()).await?;
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.total_tokens, row.total_tokens);
    assert_eq!(attempt.input_tokens, Some(120));
    assert_eq!(attempt.fresh_input_tokens, Some(40));
    assert_eq!(attempt.cache_read_tokens, Some(80));
    assert_eq!(attempt.cache_write_tokens, None);
    assert_eq!(attempt.output_tokens, None);

    let usage = runtime
        .overview(row.created_ms, row.created_ms + 1, vec![])
        .await?;
    assert_eq!(Some(usage.total_tokens), row.total_tokens);
    assert_eq!((usage.requests, usage.measured_calls), (1, 1));
    assert_eq!(
        (usage.unknown_total_calls, usage.unknown_usage_calls),
        (0, 1)
    );
    assert_eq!((usage.input_tokens, usage.cached_tokens), (40, 80));
    assert_eq!((usage.output_tokens, usage.cache_write_tokens), (0, 0));
    assert_eq!((usage.input_calls, usage.output_calls), (1, 0));
    assert_eq!((usage.cache_read_calls, usage.cache_write_calls), (1, 0));
    assert_eq!(usage.series.len(), 1);
    let bucket = &usage.series[0];
    assert_eq!(bucket.start_ms, row.created_ms / 60_000 * 60_000);
    assert_eq!(bucket.total_tokens, usage.total_tokens);
    assert_eq!(bucket.requests, usage.requests);
    assert_eq!(bucket.measured_calls, usage.measured_calls);
    assert_eq!(bucket.unknown_total_calls, usage.unknown_total_calls);
    assert_eq!(bucket.unknown_usage_calls, usage.unknown_usage_calls);
    assert_eq!(bucket.input_calls, usage.input_calls);
    assert_eq!(bucket.output_calls, usage.output_calls);
    assert_eq!(bucket.cache_read_calls, usage.cache_read_calls);
    assert_eq!(bucket.cache_write_calls, usage.cache_write_calls);
    assert_eq!((bucket.input_tokens, bucket.cached_tokens), (40, 80));
    assert_eq!((bucket.output_tokens, bucket.cache_write_tokens), (0, 0));

    let day = usage
        .calendar
        .iter()
        .find(|day| day.start_ms == row.created_ms / DAY_MS * DAY_MS)
        .unwrap();
    assert_eq!(day.total_tokens, usage.total_tokens);
    assert_eq!(day.measured_calls, usage.measured_calls);
    assert_eq!(day.unknown_total_calls, usage.unknown_total_calls);
    assert_eq!(
        usage
            .calendar
            .iter()
            .map(|day| day.total_tokens)
            .sum::<i64>(),
        usage.total_tokens
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn failed_model_test_returns_a_redacted_issue_and_recorded_id() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/v1/chat/completions",
        post(|| async { (StatusCode::BAD_REQUEST, "private provider response") }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await?;
    let model = runtime.snapshot().await?.models.remove(0);
    let receipt = runtime.test_model(&model, false).await?;
    server.abort();
    assert_eq!(receipt.status, "failed");
    assert!(!receipt.call_id.is_empty());
    assert!(receipt.metrics.is_none());
    assert!(receipt.issue.as_deref() == Some("model test failed"));
    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].id == receipt.call_id);
    assert_eq!(calls[0].status, "error");
    let attempts = runtime.call_attempts(receipt.call_id).await?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].http_status, Some(400));
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn attempt_keeps_its_public_grant_id_after_key_replacement_and_restart() -> Result<(), String>
{
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into()])
        .await?;
    let snapshot = runtime.snapshot().await?;
    let model = &snapshot.models[0];
    let channel = &snapshot.channels[0];
    let receipt = runtime.test_model(model, false).await?;
    let metrics = receipt.metrics.as_ref().unwrap();
    assert!(!metrics.tokens_estimated);
    assert_eq!(metrics.output_tokens, "5");
    let call_id = completed_test(receipt);
    assert_eq!(requests.try_recv(), Ok(()));
    let call = recorded_calls(&runtime).await.remove(0);
    assert!(call.id == call_id);
    let attempts = runtime.call_attempts(call.id.clone()).await?;
    assert_eq!(attempts.len(), 1);
    let grant = attempts[0]
        .channel_grant_id
        .clone()
        .expect("completed attempt must record channel grant id");
    assert!(grant.parse::<i64>().is_ok_and(|id| id > 0));
    runtime
        .save_channel(
            ChannelDraft {
                api_key: "fixture-replacement".into(),
                ..edit(channel)
            },
            vec!["alpha".into()],
        )
        .await?;
    let updated = runtime.snapshot().await?.channels.remove(0);
    assert_ne!(updated.revision, channel.revision);
    assert!(updated.has_enabled_grant);
    runtime.shutdown().await;

    let reopened = desktop(&directory).await;
    let restored = reopened.call_attempts(call_id).await?;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, attempts[0].id);
    assert_eq!(
        restored[0].channel_grant_id.as_deref(),
        Some(grant.as_str())
    );
    assert!(requests.is_empty());
    reopened.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn setting_the_model_window_does_not_backfill_an_unknown_call() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await?;
    let model = runtime.snapshot().await?.models.remove(0);
    let call_id = completed_test(runtime.test_model(&model, false).await?);
    assert_eq!(requests.try_recv(), Ok(()));
    runtime
        .set_model_limits(
            &model.id,
            &model.test_version,
            ModelLimits {
                context_window_tokens: "8192".into(),
                ..Default::default()
            },
        )
        .await?;
    runtime.shutdown().await;

    let reopened = desktop(&directory).await;
    let calls = recorded_calls(&reopened).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, call_id);
    assert_eq!(calls[0].context_window_tokens, None);
    assert!(requests.is_empty());
    reopened.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn call_rows_keep_selection_and_parameters_only_when_known() -> cursor_server::Result<()> {
    let directory = tempfile::tempdir().unwrap();
    let store = seed_store(&directory).await?;
    for (id, effort, fast, selection_reason) in [
        ("enabled", Some("xhigh"), true, Some(RunBinding)),
        ("disabled", Some("none"), false, Some(InvocationModel)),
        ("absent", None, false, None),
        ("legacy", Some("arbitrary provider text"), true, None),
    ] {
        store
            .start_llm_call(&NewLlmCall {
                selection_reason,
                reasoning_effort: effort.map(str::to_owned),
                fast,
                ..call(id)
            })
            .await?;
    }
    store.set_detailed_logging(true).await?;
    store
        .start_cursor_trace_if_detailed("official", None, "cursor_official", None)
        .await?;
    store.close().await;

    let runtime = desktop(&directory).await;
    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 5);
    let settings = |id: &str| {
        let call = calls.iter().find(|call| call.id == id).unwrap();
        assert_eq!(call.context_window_tokens, None, "{id}");
        (
            call.selection_reason.as_deref(),
            call.reasoning_effort.as_deref(),
            call.fast,
        )
    };
    assert_eq!(
        settings("enabled"),
        (Some("run_binding"), Some("xhigh"), Some(true))
    );
    assert_eq!(
        settings("disabled"),
        (Some("invocation_model"), Some("none"), Some(false))
    );
    assert_eq!(settings("absent"), (None, None, Some(false)));
    assert_eq!(settings("legacy"), (None, None, Some(true)));
    assert_eq!(settings("cursor:official"), (None, None, None));
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn git_commit_query_and_export_exclude_legacy_and_editor_rows() -> cursor_server::Result<()> {
    let directory = tempfile::tempdir().unwrap();
    let store = seed_store(&directory).await?;
    for (id, selection_reason) in [
        ("commit-message-current", Some(CommitSetting)),
        ("commit-message-legacy", None),
        ("cursor-editor-other", Some(CommitSetting)),
    ] {
        store
            .start_llm_call(&NewLlmCall {
                selection_reason,
                ..call(id)
            })
            .await?;
    }
    store.close().await;

    let runtime = desktop(&directory).await;
    for (source, id) in [
        ("git_commit", "commit-message-current"),
        ("local_byok", "commit-message-legacy"),
        ("cursor_editor", "cursor-editor-other"),
    ] {
        let mut query = call_query();
        query.source = Some(source.into());
        let page = runtime.call_page(query).await.unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.calls[0].id, id);
        assert_eq!(page.calls[0].route, source);
    }
    let mut query = call_query();
    query.source = Some("git_commit".into());
    query.search = "git 提交".into();
    query.routes = vec!["git_commit".into()];
    let target = directory.path().join("commits.json");
    let saved = runtime
        .export_calls_to(query, target.clone(), runtime.start_export().unwrap())
        .await
        .unwrap();
    assert_eq!((saved.total_calls, saved.exported_calls), (1, 1));
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(target)?)?;
    let row = &value["calls"][0];
    assert_eq!(row["route"], "git_commit");
    assert_eq!(row["call_id"], "commit-message-current");
    assert_eq!(row["metadata"]["selection_reason"], "commit_setting");
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn grok_cli_source_agrees_across_desktop_queries_and_export() -> cursor_server::Result<()> {
    let directory = tempfile::tempdir().unwrap();
    let store = seed_store(&directory).await?;
    let samples = [
        ("grok-cli-current", Some(InvocationModel), "grok_cli"),
        ("grok-cli-legacy", None, "local_byok"),
        ("agent-review-one", Some(InvocationModel), "agent_review"),
        ("cursor-editor-one", Some(InvocationModel), "cursor_editor"),
    ];
    for (id, selection_reason, _) in samples {
        store
            .start_llm_call(&NewLlmCall {
                model_id: "shared-model".into(),
                display_name: "Grok CLI".into(),
                selection_reason,
                ..call(id)
            })
            .await?;
    }
    store.close().await;

    let runtime = desktop(&directory).await;
    {
        let gateway = runtime.gateway().await.unwrap();
        let summaries = gateway.control().calls(20).await?;
        assert_eq!(summaries.len(), samples.len());
        for (id, reason, route) in samples {
            let summary = summaries.iter().find(|row| row.call.call_id == id).unwrap();
            assert_eq!(summary.route, route);
            let detail = gateway.control().call(id).await?;
            assert_eq!(detail.call.route, route);
            assert_eq!(detail.call.call.selection_reason, reason);
        }
    }

    let mut query = call_query();
    query.source = Some("grok_cli".into());
    let page = runtime.call_page(query).await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.calls[0].id, "grok-cli-current");
    assert_eq!(page.calls[0].route, "grok_cli");
    let mut search = call_query();
    search.search = "grok cli".into();
    search.routes = vec!["grok_cli".into()];
    let target = directory.path().join("grok.json");
    let saved = runtime
        .export_calls_to(search, target.clone(), runtime.start_export().unwrap())
        .await
        .unwrap();
    assert_eq!((saved.total_calls, saved.exported_calls), (1, 1));
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(target)?)?;
    let row = &value["calls"][0];
    assert_eq!(row["route"], page.calls[0].route);
    assert_eq!(row["call_id"], page.calls[0].id);
    assert_eq!(row["metadata"]["selection_reason"], "invocation_model");
    runtime.shutdown().await;
    Ok(())
}
