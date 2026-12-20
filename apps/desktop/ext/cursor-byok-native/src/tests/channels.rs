use axum::{
    Json, Router,
    http::{HeaderMap, Method, Uri, header::CONTENT_TYPE},
    response::Redirect,
    routing::get,
};
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc};

use super::{RESPONSE, calls::completed_test, desktop, draft, edit, provider, recorded_calls};
use crate::{
    ChannelDraft, DiscoveredModel, ModelContextHint, ModelLimits, Snapshot, runtime::Runtime,
};

fn undeclared(id: &str) -> DiscoveredModel {
    DiscoveredModel {
        id: id.into(),
        context_window_tokens: None,
        max_input_tokens: None,
        max_output_tokens: None,
        image_input: None,
    }
}

fn selected_ids(models: Vec<DiscoveredModel>) -> Vec<String> {
    models.into_iter().map(|model| model.id).collect()
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

async fn counted_destination() -> (String, mpsc::UnboundedReceiver<()>) {
    let (sent, received) = mpsc::unbounded_channel();
    let origin = serve(Router::new().fallback(move || async move {
        sent.send(()).unwrap();
        ([(CONTENT_TYPE, "text/event-stream")], RESPONSE)
    }))
    .await;
    (origin, received)
}

async fn reject_draft(runtime: &Runtime, input: impl Fn() -> ChannelDraft) {
    assert_eq!(
        runtime.discover_channel(input()).await.unwrap_err(),
        "channel discovery failed"
    );
    assert_eq!(
        runtime
            .save_channel(input(), vec!["alpha".into(), "beta".into()])
            .await
            .unwrap_err(),
        "channel save failed"
    );
}

#[tokio::test]
async fn catalog_declarations_do_not_set_model_limits_or_start_inference() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (sent, mut requests) = mpsc::unbounded_channel();
    let url = serve(
        Router::new().fallback(move |method: Method, uri: Uri| async move {
            sent.send((method, uri.path().to_owned())).unwrap();
            Json(json!({"data":[
                {"id":"vision", "context_length":131072,
                 "top_provider":{"max_completion_tokens":8192},
                 "architecture":{"input_modalities":["text","image"]}},
                {"id":"text", "architecture":{"input_modalities":["text"]}},
                {"id":"unknown"}
            ]}))
        }),
    )
    .await;
    let input = || draft(&url, "Catalog");
    let models = runtime.discover_channel(input()).await?;
    assert_eq!(requests.try_recv(), Ok((Method::GET, "/v1/models".into())));
    assert_eq!(
        models,
        [
            DiscoveredModel {
                image_input: Some(false),
                ..undeclared("text")
            },
            undeclared("unknown"),
            DiscoveredModel {
                context_window_tokens: Some(131_072),
                max_output_tokens: Some(8192),
                image_input: Some(true),
                ..undeclared("vision")
            },
        ]
    );
    assert!(runtime.snapshot().await?.models.is_empty());
    runtime.save_channel(input(), selected_ids(models)).await?;
    let saved = runtime.snapshot().await?.models;
    assert_eq!(saved.len(), 3);
    for model in saved {
        assert_eq!(
            runtime.model_limits(&model.id, &model.test_version).await?,
            ModelLimits::default()
        );
    }
    assert!(requests.is_empty());
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn create_and_edit_drafts_cannot_exchange_revision_requirements() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = counted_destination().await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into()])
        .await?;
    let saved = runtime.snapshot().await?.channels.remove(0);
    assert!(!saved.revision.is_empty());
    reject_draft(&runtime, || ChannelDraft {
        revision: saved.revision.clone(),
        ..draft(&url, "New")
    })
    .await;
    reject_draft(&runtime, || ChannelDraft {
        revision: String::new(),
        ..edit(&saved)
    })
    .await;
    let after = runtime.snapshot().await?;
    assert_eq!(after.channels.len(), 1);
    assert_eq!(after.channels[0].revision, saved.revision);
    assert!(requests.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn stale_drafts_do_not_follow_key_updates_or_model_selections() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (received, mut requests) = mpsc::unbounded_channel();
    let url = serve(Router::new().fallback(move || async move {
        received.send(()).unwrap();
        Json(json!({"data":[{"id":"alpha"},{"id":"beta"}]}))
    }))
    .await;
    let (other, redirected) = counted_destination().await;
    let create = || draft(&url, "Local");
    let models = runtime.discover_channel(create()).await?;
    assert_eq!(models, [undeclared("alpha"), undeclared("beta")]);
    assert_eq!(requests.try_recv(), Ok(()));
    runtime.save_channel(create(), selected_ids(models)).await?;
    let mut saved = runtime.snapshot().await?.channels.remove(0);
    let key_bytes = std::fs::read(directory.path().join("credential.key")).unwrap();
    assert_eq!(key_bytes.len(), 32);
    for replace_key in [true, false] {
        if replace_key {
            runtime
                .save_channel(
                    ChannelDraft {
                        api_key: "fixture-backup".into(),
                        ..edit(&saved)
                    },
                    vec!["alpha".into(), "beta".into()],
                )
                .await?;
        } else {
            runtime
                .save_channel(edit(&saved), vec!["alpha".into()])
                .await?;
        }
        let current = runtime.snapshot().await?.channels.remove(0);
        assert_ne!(current.revision, saved.revision);
        assert_eq!(current.base_url, saved.base_url);
        assert_eq!(current.protocol, saved.protocol);
        assert!(current.has_enabled_grant);
        reject_draft(&runtime, || edit(&saved)).await;
        for destination in [&url, &other] {
            reject_draft(&runtime, || ChannelDraft {
                base_url: destination.clone(),
                api_key: "fixture-replacement".into(),
                ..edit(&saved)
            })
            .await;
        }
        assert!(requests.is_empty() && redirected.is_empty());
        assert_eq!(
            std::fs::read(directory.path().join("credential.key")).unwrap(),
            key_bytes
        );
        let unchanged = runtime.snapshot().await?.channels.remove(0);
        assert_eq!(unchanged.revision, current.revision);
        assert_eq!(unchanged.models, current.models);
        saved = current;
    }

    let fresh = runtime.discover_channel(edit(&saved)).await?;
    assert_eq!(fresh, [undeclared("alpha"), undeclared("beta")]);
    assert_eq!(requests.try_recv(), Ok(()));
    runtime
        .save_channel(edit(&saved), selected_ids(fresh))
        .await?;
    assert_eq!(runtime.snapshot().await?.models.len(), 2);
    assert!(requests.is_empty() && redirected.is_empty());
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unavailable_credentials_record_only_a_pre_send_model_test() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let (url, mut requests) = counted_destination().await;
    {
        let runtime = desktop(&directory).await;
        runtime
            .save_channel(draft(&url, "Local"), vec!["alpha".into()])
            .await?;
        runtime.shutdown().await;
    }
    let db_bytes = std::fs::read(directory.path().join("cursor-byok.db")).unwrap();
    assert!(
        !db_bytes
            .windows(b"fixture-only".len())
            .any(|w| w == b"fixture-only"),
        "database must not store plaintext API keys"
    );
    let runtime = std::sync::Arc::new(
        Runtime::new(
            crate::DataDirectory::Local(directory.path().to_path_buf()),
            "2.0.3".into(),
        )
        .with_credentials(cursor_server::store::Credentials::unavailable()),
    );
    runtime.start().await?;
    let saved = runtime.snapshot().await?;
    let model = &saved.models[0];
    assert_eq!(
        runtime.discover_channel(edit(&saved.channels[0])).await,
        Err("credentials unavailable".into())
    );
    assert_eq!(
        runtime
            .save_channel(draft(&url, "Additional"), vec!["beta".into()])
            .await,
        Err("credentials unavailable".into())
    );
    assert_eq!(runtime.snapshot().await?.channels.len(), 1);
    assert!(recorded_calls(&runtime).await.is_empty());
    let failed = runtime.test_model(model).await?;
    assert_eq!(failed.status, "failed");
    assert!(!failed.call_id.is_empty());
    assert!(failed.metrics.is_none());
    assert!(failed.issue.as_deref() == Some("credentials unavailable"));
    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].id == failed.call_id);
    assert_eq!(calls[0].route, "model_test");
    assert_eq!(calls[0].status, "error");
    assert_eq!(calls[0].send_state, "failed_before_send");
    let attempts = runtime.call_attempts(calls[0].id.clone()).await?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].send_state, "failed_before_send");
    assert_eq!(attempts[0].error_kind.as_deref(), Some("configuration"));
    assert_eq!(attempts[0].started_at_ms, None);
    assert_eq!(attempts[0].http_status, None);
    assert!(requests.is_empty());
    runtime.shutdown().await;

    let runtime = desktop(&directory).await;
    let saved = runtime.snapshot().await?;
    let recovered = completed_test(runtime.test_model(&saved.models[0]).await?);
    assert!(recovered != failed.call_id);
    assert_eq!(requests.try_recv(), Ok(()));
    assert!(requests.is_empty());
    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .any(|call| call.id == recovered && call.status == "completed")
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn test_confirmation_cannot_follow_a_changed_or_reenabled_target() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (north, requests_north) = counted_destination().await;
    let (south, requests_south) = counted_destination().await;
    let models = vec!["alpha".into()];
    runtime
        .save_channel(
            draft(&format!("{north}/private-one"), "Local"),
            models.clone(),
        )
        .await?;
    let mut snapshot = runtime.snapshot().await?;
    let mut confirmed = snapshot.models.remove(0);
    assert_eq!(confirmed.origin, north);
    assert!(!confirmed.test_version.trim().is_empty());
    for (origin, path, protocol) in [
        (&south, "private-one", "openai-chat"),
        (&south, "private-two", "openai-chat"),
        (&south, "private-two", "openai-responses"),
    ] {
        let queued = runtime.test_model(&confirmed);
        let update = ChannelDraft {
            id: snapshot.channels[0].id.clone(),
            revision: snapshot.channels[0].revision.clone(),
            protocol: protocol.into(),
            ..draft(&format!("{origin}/{path}"), "Local")
        };
        runtime.save_channel(update, models.clone()).await?;
        snapshot = runtime.snapshot().await?;
        let current = snapshot.models.remove(0);
        assert_eq!(current.id, confirmed.id);
        assert_eq!(&current.origin, origin);
        assert_eq!(current.protocol, protocol);
        assert!(!current.test_version.trim().is_empty());
        assert!(!current.test_version.contains("private-"));
        assert!(!current.test_version.contains(origin.as_str()));
        assert_ne!(current.test_version, confirmed.test_version);
        assert!(queued.await.is_err());
        confirmed = current;
    }
    runtime
        .save_channel(edit(&snapshot.channels[0]), Vec::new())
        .await?;
    let disabled = runtime.snapshot().await?.channels.remove(0);
    runtime.save_channel(edit(&disabled), models).await?;
    let restored = runtime.snapshot().await?.models.remove(0);
    assert_eq!(restored.id, confirmed.id);
    assert_ne!(restored.test_version, confirmed.test_version);
    assert!(runtime.test_model(&confirmed).await.is_err());
    assert!(requests_north.is_empty() && requests_south.is_empty());
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn explicit_test_rejects_borrowed_versions_and_runs_for_non_default_models()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = counted_destination().await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into(), "beta".into()])
        .await?;
    let snapshot = runtime.snapshot().await?;
    let second = snapshot.models[1].id.clone();
    runtime.set_default(second).await?;

    let mut models = runtime.snapshot().await?.models;
    let explicit = models.remove(0);
    let mut forged = models.remove(0);
    assert!(!explicit.is_default);
    assert!(forged.is_default);
    assert_ne!(explicit.test_version, forged.test_version);
    forged.test_version.clone_from(&explicit.test_version);
    assert!(runtime.test_model(&forged).await.is_err());
    assert!(requests.is_empty());
    assert!(recorded_calls(&runtime).await.is_empty());

    let call_id = completed_test(runtime.test_model(&explicit).await?);
    assert_eq!(requests.try_recv(), Ok(()));
    assert!(requests.is_empty());
    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].id == call_id);
    assert_eq!(calls[0].model, explicit.model);
    assert_eq!(calls[0].status, "completed");
    assert_eq!(runtime.call_attempts(calls[0].id.clone()).await?.len(), 1);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn explicit_default_validates_id_and_persists_across_restart() -> Result<(), String> {
    fn ids(snapshot: &Snapshot) -> Vec<String> {
        snapshot.models.iter().map(|row| row.id.clone()).collect()
    }

    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "North"), vec!["alpha".into(), "beta".into()])
        .await?;
    runtime
        .save_channel(draft(&url, "South"), vec!["alpha".into()])
        .await?;
    let initial = ids(&runtime.snapshot().await?);
    assert_eq!(initial.len(), 3);
    let selected = initial[2].clone();
    runtime.set_default(selected.clone()).await?;
    assert_eq!(
        runtime.set_default("  ".into()).await.unwrap_err(),
        "missing model"
    );
    assert_eq!(
        runtime.set_default("unknown-id".into()).await.unwrap_err(),
        "default model unavailable"
    );
    let saved = runtime.snapshot().await?;
    for row in &saved.models {
        assert_eq!(row.is_default, row.id == selected);
    }
    runtime.shutdown().await;
    assert_eq!(
        runtime.set_default(selected.clone()).await.unwrap_err(),
        "gateway closed"
    );

    let reopened = desktop(&directory).await;
    let restored = reopened.snapshot().await?;
    assert_eq!(ids(&restored), initial);
    for row in &restored.models {
        assert_eq!(row.is_default, row.id == selected);
    }
    assert!(recorded_calls(&reopened).await.is_empty());
    assert!(requests.is_empty());
    reopened.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn save_channel_with_contexts_handles_providers_validation_duplicates_and_protocol_switch()
-> Result<(), String> {
    fn hint(model: &str, context_window_tokens: i64) -> ModelContextHint {
        ModelContextHint {
            model: model.into(),
            context_window_tokens,
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let url = serve(Router::new().route(
        "/v1/models",
        get(|| async {
            Json(json!({
                "data": [{
                    "id": "claude-sonnet",
                    "max_input_tokens": 200_000,
                    "max_tokens": 8192
                }]
            }))
        }),
    ))
    .await;

    // Anthropic max_input_tokens discovery + save populates context window without max_output_tokens.
    let anthropic = || ChannelDraft {
        protocol: "anthropic".into(),
        ..draft(&url, "Anthropic")
    };
    let discovered = runtime.discover_channel(anthropic()).await?;
    assert_eq!(
        discovered,
        [DiscoveredModel {
            id: "claude-sonnet".into(),
            context_window_tokens: None,
            max_input_tokens: Some(200_000),
            max_output_tokens: Some(8192),
            image_input: None,
        }]
    );
    let hints: Vec<_> = discovered
        .iter()
        .filter_map(|model| {
            let tokens = model.context_window_tokens.or(model.max_input_tokens)?;
            Some(hint(&model.id, tokens))
        })
        .collect();
    runtime
        .save_channel_with_contexts(anthropic(), selected_ids(discovered), hints)
        .await?;
    let claude = runtime.snapshot().await?.models.remove(0);
    assert_eq!(claude.context_window_tokens, Some(200_000));
    assert_eq!(
        runtime
            .model_limits(&claude.id, &claude.test_version)
            .await?,
        ModelLimits {
            context_window_tokens: "200000".into(),
            max_output_tokens: String::new(),
        }
    );

    // Gemini inputTokenLimit discovery + save populates context window without max_output_tokens.
    let (gemini_url, _gemini_requests) = super::gemini::provider().await;
    let gemini = || ChannelDraft {
        protocol: "gemini".into(),
        ..draft(&gemini_url, "Gemini")
    };
    let gemini_discovered = runtime.discover_channel(gemini()).await?;
    let gemini_hints: Vec<_> = gemini_discovered
        .iter()
        .filter_map(|model| {
            let tokens = model.context_window_tokens.or(model.max_input_tokens)?;
            Some(hint(&model.id, tokens))
        })
        .collect();
    runtime
        .save_channel_with_contexts(gemini(), selected_ids(gemini_discovered), gemini_hints)
        .await?;
    let gemini_model = runtime
        .snapshot()
        .await?
        .models
        .into_iter()
        .find(|row| row.model == "gemini-text")
        .unwrap();
    assert_eq!(gemini_model.context_window_tokens, Some(1_048_576));
    assert_eq!(
        runtime
            .model_limits(&gemini_model.id, &gemini_model.test_version)
            .await?,
        ModelLimits {
            context_window_tokens: "1048576".into(),
            max_output_tokens: String::new(),
        }
    );

    // Validation: invalid values, whitespace-padded keys, duplicate keys (first valid kept),
    // max i32 boundary, and unselected models ignored.
    let validation_models = vec![
        "zero".into(),
        "negative".into(),
        "overflow".into(),
        "padded".into(),
        "duplicate".into(),
        "max-bound".into(),
    ];
    runtime
        .save_channel_with_contexts(
            draft(&url, "Validation"),
            validation_models,
            vec![
                hint("", 131_072),
                hint("   ", 131_072),
                hint("unselected", 131_072),
                hint("zero", 0),
                hint("negative", -1),
                hint("negative", i64::MIN),
                hint("overflow", i64::from(i32::MAX) + 1),
                hint("overflow", i64::MAX),
                hint("  padded  ", 131_072),
                hint("duplicate", 262_144),
                hint("duplicate", 65_536),
                hint("duplicate", 0),
                hint(" duplicate ", -10),
                hint("max-bound", i64::from(i32::MAX)),
            ],
        )
        .await?;
    let snapshot = runtime.snapshot().await?;
    let window_of = |model_name: &str| {
        snapshot
            .models
            .iter()
            .find(|row| row.model == model_name)
            .unwrap()
            .context_window_tokens
    };
    assert_eq!(window_of("zero"), None);
    assert_eq!(window_of("negative"), None);
    assert_eq!(window_of("overflow"), None);
    assert_eq!(window_of("padded"), Some(131_072));
    assert_eq!(window_of("duplicate"), Some(262_144));
    assert_eq!(window_of("max-bound"), Some(i32::MAX));
    assert!(!snapshot.models.iter().any(|row| row.model == "unselected"));

    // Switching protocol (openai-chat -> anthropic) cleanly replaces declared context without
    // triggering "model limits conflict".
    runtime
        .save_channel_with_contexts(
            draft(&url, "Switch"),
            vec!["shared".into()],
            vec![hint("shared", 131_072)],
        )
        .await?;
    let before_switch = runtime.snapshot().await?;
    let switch_channel = before_switch
        .channels
        .iter()
        .find(|row| row.name == "Switch")
        .unwrap();
    let switch_model = before_switch
        .models
        .iter()
        .find(|row| row.channel_id == switch_channel.id)
        .unwrap();
    assert_eq!(switch_model.context_window_tokens, Some(131_072));
    runtime
        .save_channel_with_contexts(
            ChannelDraft {
                protocol: "anthropic".into(),
                api_key: "fixture-switch-key".into(),
                ..edit(switch_channel)
            },
            vec!["shared".into()],
            vec![hint("shared", 200_000)],
        )
        .await?;
    let after_switch = runtime.snapshot().await?;
    let switched_channel = after_switch
        .channels
        .iter()
        .find(|row| row.id == switch_channel.id)
        .unwrap();
    let switched_model = after_switch
        .models
        .iter()
        .find(|row| row.channel_id == switch_channel.id)
        .unwrap();
    assert_eq!(switched_model.protocol, "anthropic");
    assert_eq!(switched_model.context_window_tokens, Some(200_000));
    assert_eq!(
        runtime
            .model_limits(&switched_model.id, &switched_model.test_version)
            .await?,
        ModelLimits {
            context_window_tokens: "200000".into(),
            max_output_tokens: String::new(),
        }
    );

    // Switching protocol again without hints clears the previous declared context cleanly.
    runtime
        .save_channel_with_contexts(
            ChannelDraft {
                protocol: "openai-chat".into(),
                api_key: "fixture-switch-back".into(),
                ..edit(switched_channel)
            },
            vec!["shared".into()],
            Vec::new(),
        )
        .await?;
    let cleared_model = runtime
        .snapshot()
        .await?
        .models
        .into_iter()
        .find(|row| row.channel_id == switch_channel.id)
        .unwrap();
    assert_eq!(cleared_model.protocol, "openai-chat");
    assert_eq!(cleared_model.context_window_tokens, None);
    assert_eq!(
        runtime
            .model_limits(&cleared_model.id, &cleared_model.test_version)
            .await?,
        ModelLimits::default()
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn discovery_is_explicit_and_accounts_at_one_address_stay_separate_after_restart() {
    let (received, mut requests) = mpsc::unbounded_channel();
    let url = serve(Router::new().route(
        "/v1/models",
        get(move |headers: HeaderMap| async move {
            received.send(()).unwrap();
            let personal = match headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
            {
                Some("Bearer fixture-only-north") => "north",
                Some("Bearer fixture-only-south") => "south",
                _ => "unknown",
            };
            Json(json!({"data": [{"id": "common"}, {"id": personal}, {"id": "common"}]}))
        }),
    ))
    .await;
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    for (index, account) in ["north", "south"].into_iter().enumerate() {
        let input = || ChannelDraft {
            api_key: format!("fixture-only-{account}"),
            ..draft(&url, "Local")
        };
        let catalog = runtime.discover_channel(input()).await.unwrap();
        assert_eq!(catalog, [undeclared("common"), undeclared(account)]);
        assert_eq!(requests.try_recv(), Ok(()));
        assert_eq!(runtime.snapshot().await.unwrap().channels.len(), index);
        runtime
            .save_channel(input(), selected_ids(catalog))
            .await
            .unwrap();
        assert!(requests.is_empty());
    }
    let saved = runtime.snapshot().await.unwrap();
    assert_eq!(saved.channels.len(), 2);
    assert_eq!(saved.models.len(), 4);
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime.shutdown().await;

    let reopened = desktop(&directory).await;
    let restored = reopened.snapshot().await.unwrap();
    assert!(requests.is_empty());
    assert_eq!(restored.channels.len(), 2);
    for channel in restored.channels {
        let original = saved
            .channels
            .iter()
            .find(|row| row.id == channel.id)
            .unwrap();
        assert_eq!(original.models, channel.models);
        let catalog = reopened.discover_channel(edit(&channel)).await.unwrap();
        assert_eq!(requests.try_recv(), Ok(()));
        assert_eq!(catalog.len(), 2);
        for model in &channel.models {
            assert!(model.selected && catalog.contains(&undeclared(&model.model)));
        }
    }
    assert!(requests.is_empty());
    reopened.shutdown().await;
}

#[tokio::test]
async fn neither_redirects_nor_a_changed_address_receive_saved_credentials() {
    let (received, requests) = mpsc::unbounded_channel();
    let other = serve(Router::new().fallback(move || async move {
        received.send(()).unwrap();
        Json(json!({"data": [{"id": "unexpected"}]}))
    }))
    .await;
    let destination = format!("{other}/v1/models");
    let (redirected, mut redirects) = mpsc::unbounded_channel();
    let url = serve(Router::new().route(
        "/v1/models",
        get(move || async move {
            redirected.send(()).unwrap();
            Redirect::temporary(&destination)
        }),
    ))
    .await;
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into()])
        .await
        .unwrap();
    let saved = runtime.snapshot().await.unwrap().channels.remove(0);
    assert!(runtime.discover_channel(edit(&saved)).await.is_err());
    assert_eq!(redirects.try_recv(), Ok(()));
    let changed = || ChannelDraft {
        base_url: other.clone(),
        ..edit(&saved)
    };
    assert!(runtime.discover_channel(changed()).await.is_err());
    assert!(
        runtime
            .save_channel(changed(), vec![saved.models[0].model.clone()])
            .await
            .is_err()
    );
    assert!(requests.is_empty());
    assert_eq!(
        runtime.snapshot().await.unwrap().channels[0].base_url,
        saved.base_url
    );
    runtime.shutdown().await;
}
