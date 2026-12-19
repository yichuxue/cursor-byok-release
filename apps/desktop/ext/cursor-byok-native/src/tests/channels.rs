use axum::{
    Json, Router,
    http::{HeaderMap, Method, Uri, header::CONTENT_TYPE},
    response::Redirect,
    routing::get,
};
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc};

use super::{
    CREDENTIALS_DIR, RESPONSE, calls::completed_test, desktop, draft, edit, provider,
    recorded_calls,
};
use crate::{ChannelDraft, DiscoveredModel, ModelLimits, Snapshot, runtime::Runtime};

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
    let files = || {
        std::fs::read_dir(directory.path().join(CREDENTIALS_DIR))
            .unwrap()
            .count()
    };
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
                .set_models_enabled(std::slice::from_ref(&saved.models[1].id), false)
                .await?;
        }
        let current = runtime.snapshot().await?.channels.remove(0);
        assert_ne!(current.revision, saved.revision);
        assert_eq!(current.base_url, saved.base_url);
        assert_eq!(current.protocol, saved.protocol);
        assert!(current.has_enabled_grant);
        let before = files();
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
        assert_eq!(files(), before);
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
    let runtime = desktop(&directory).await;
    let (url, mut requests) = counted_destination().await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into()])
        .await?;
    let root = directory.path().join(CREDENTIALS_DIR);
    let offline = directory.path().join("offline");
    std::fs::rename(&root, &offline).unwrap();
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
    let failed = runtime.test_model(model, false).await?;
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
    assert!(!root.exists());
    assert!(requests.is_empty());

    std::fs::rename(offline, root).unwrap();
    let recovered = completed_test(runtime.test_model(model, false).await?);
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
        let queued = runtime.test_model(&confirmed, false);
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
    let ids = std::slice::from_ref(&confirmed.id);
    runtime.set_models_enabled(ids, false).await?;
    runtime.set_models_enabled(ids, true).await?;
    let restored = runtime.snapshot().await?.models.remove(0);
    assert_eq!(restored.id, confirmed.id);
    assert_ne!(restored.test_version, confirmed.test_version);
    assert!(runtime.test_model(&confirmed, false).await.is_err());
    assert!(requests_north.is_empty() && requests_south.is_empty());
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn explicit_test_survives_reordering_but_rejects_borrowed_versions() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = counted_destination().await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into(), "beta".into()])
        .await?;
    let snapshot = runtime.snapshot().await?;
    let first = snapshot.models[0].id.clone();
    let second = snapshot.models[1].id.clone();
    runtime.set_default(first.clone()).await?;
    let previous = runtime.snapshot().await?.models.remove(0);
    assert!(previous.is_default);
    let default_test = runtime.test_model(&previous, true);
    runtime.set_default(second.clone()).await?;
    assert!(default_test.await.is_err());

    let mut models = runtime.snapshot().await?.models;
    let explicit = models.remove(0);
    let mut forged = models.remove(0);
    assert!(!explicit.is_default);
    assert_ne!(explicit.test_version, forged.test_version);
    forged.test_version.clone_from(&explicit.test_version);
    assert!(runtime.test_model(&forged, false).await.is_err());
    assert!(requests.is_empty());
    assert!(recorded_calls(&runtime).await.is_empty());

    let approved = runtime.test_model(&explicit, false);
    runtime
        .reorder_models(vec![first.clone(), second.clone()], vec![second, first])
        .await?;
    let refreshed = runtime.snapshot().await?;
    assert_eq!(refreshed.models[1].id, explicit.id);
    assert_eq!(refreshed.models[1].test_version, explicit.test_version);
    let call_id = completed_test(approved.await?);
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
async fn catalog_order_and_explicit_default_are_independent_across_restart() -> Result<(), String> {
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
    let previous = ids(&runtime.snapshot().await?);
    assert_eq!(previous.len(), 3);
    let mut ordered = previous.clone();
    ordered.reverse();
    let selected = previous[0].clone();
    runtime.set_default(selected.clone()).await?;
    runtime
        .reorder_models(previous.clone(), ordered.clone())
        .await?;
    let mut next = ordered.clone();
    next.rotate_left(1);
    for (before, after) in [
        (previous, next.clone()),
        (ordered.clone(), vec![selected.clone(); 3]),
        (ordered.clone(), vec!["untrusted-id".into()]),
    ] {
        assert_eq!(
            runtime.reorder_models(before, after).await.unwrap_err(),
            "model reorder failed"
        );
    }
    assert_eq!(
        runtime.set_default("  ".into()).await.unwrap_err(),
        "missing model"
    );
    let saved = runtime.snapshot().await?;
    assert_eq!(ids(&saved), ordered);
    for row in &saved.models {
        assert_eq!(row.is_default, row.id == selected);
    }
    runtime.clear_default().await?;
    runtime.reorder_models(ordered, next.clone()).await?;
    let cleared = runtime.snapshot().await?;
    assert_eq!(ids(&cleared), next);
    assert!(cleared.models.iter().all(|row| !row.is_default));
    assert!(
        cleared
            .channels
            .iter()
            .all(|row| row.default_model.is_empty())
    );
    runtime.shutdown().await;
    assert!(runtime.clear_default().await.is_err());
    assert!(
        runtime
            .reorder_models(next.clone(), next.clone())
            .await
            .is_err()
    );

    let reopened = desktop(&directory).await;
    let restored = reopened.snapshot().await?;
    assert_eq!(ids(&restored), next);
    assert!(restored.models.iter().all(|row| !row.is_default));
    assert!(recorded_calls(&reopened).await.is_empty());
    assert!(requests.is_empty());
    reopened.shutdown().await;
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
