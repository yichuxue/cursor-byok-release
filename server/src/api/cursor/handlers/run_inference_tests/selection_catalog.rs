use super::*;
use crate::{
    cursor::services::official_catalog::OfficialSlug,
    model::{ModelLatency, SelectionReason},
    network::NetworkClients,
    provider::ProviderRouter,
    Config,
};
use axum::{body::BodyDataStream, routing::post, Json};
use pb::{
    run_inference_client_message::Message as Client,
    run_inference_server_message::Message as Server,
    run_inference_subagent_model_override::Selection,
};

fn selected(model_id: &str, values: &[(&str, &str)]) -> pb::InferenceRequestedModel {
    pb::InferenceRequestedModel {
        model_id: model_id.into(),
        parameters: values
            .iter()
            .map(|(id, value)| pb::InferenceModelParameterValue {
                id: (*id).into(),
                value: (*value).into(),
            })
            .collect(),
        ..Default::default()
    }
}

fn run(model_id: &str) -> pb::RunInferenceRunRequest {
    pb::RunInferenceRunRequest {
        conversation_id: "selection-catalog-conversation".into(),
        requested_model: Some(selected(model_id, &[])),
        ..Default::default()
    }
}

async fn send(router: &Router, request_id: &str, sequence: i64, message: Client) {
    append(
        router,
        request_id,
        sequence,
        pb::RunInferenceClientMessage {
            message: Some(message),
        },
    )
    .await;
}

async fn subscribe(router: &Router, request_id: &str) -> BodyDataStream {
    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body().into_data_stream()
}

async fn invocation_end(output: &mut BodyDataStream, invocation_id: &str) {
    loop {
        if let Some(Server::InvocationEnd(end)) = next_message(output).await.message {
            assert_eq!(end.invocation_id, invocation_id);
            assert_eq!(end.error, None);
            return;
        }
    }
}

fn invoke(invocation_id: &str, request: pb::InferenceStreamRequest) -> Client {
    Client::InvokeModel(pb::RunInferenceInvokeModel {
        invocation_id: invocation_id.into(),
        request: Some(pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: 1,
                content: Some(pb::inference_core_message::Content::Text(
                    "Check the selected model".into(),
                )),
                ..Default::default()
            }],
            ..request
        }),
        ..Default::default()
    })
}

#[tokio::test]
async fn client_invocation_checks_both_model_fields_after_a_stable_id_handshake() {
    check_invocation_binding(false).await;
}

#[tokio::test]
async fn client_invocation_checks_both_model_fields_after_an_alias_handshake() {
    check_invocation_binding(true).await;
}

async fn check_invocation_binding(via_alias: bool) {
    let (directory, store) = temp_store().await;
    let (capture, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let supplier = Router::new().route(
        OPENAI_CHAT_ENDPOINT,
        post(move |Json(body): Json<serde_json::Value>| async move {
            capture.send(body).unwrap();
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let input = ModelConfigInput {
        display_name: "Composer 2".into(),
        model_id: "shared-upstream".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        ..model_input()
    };
    let supplier = tokio::spawn(async move { axum::serve(listener, supplier).await.unwrap() });
    let bound = store.create_model(&input).await.unwrap();
    let other = store
        .create_model(&ModelConfigInput {
            display_name: "Other Child".into(),
            ..input.clone()
        })
        .await
        .unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        config.provider_request_timeout,
        config.provider_stream_idle_timeout,
    ));
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) = router_with_upstream(store.clone(), provider, upstream);
    known_official(&inference);
    let request = "bound-invocation";
    let stable = bound.model_hash.as_str();
    let slug = format!("composer-2-{}", &stable[..6]);
    let handshake = if via_alias { slug.as_str() } else { stable };
    send(&router, request, 0, Client::RunRequest(run(handshake))).await;
    let mut output = subscribe(&router, request).await;
    let Some(Server::RunReady(ready)) = next_message(&mut output).await.message else {
        panic!("expected RunReady");
    };
    let policies = ready
        .prompt_model_metadata
        .unwrap()
        .subagent_model_config
        .unwrap()
        .models;
    let policy = policies.iter().find(|policy| policy.slug == slug).unwrap();
    assert!(policy.advertised && policy.legacy_aliases.contains(&bound.display_name));
    assert!(!policy.legacy_aliases.contains(&bound.model_id));
    store
        .update_model(
            stable,
            &ModelConfigInput {
                display_name: "Renamed".into(),
                ..input
            },
            None,
        )
        .await
        .unwrap();
    inference.catalog().remember_run_ready(
        [0; 32],
        vec![OfficialSlug {
            slug: slug.clone(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![bound.display_name.clone()],
        }],
    );

    let mut sequence = 0;
    for (direct, nested) in [
        (Some(other.model_hash.as_str()), None),
        (Some(stable), Some("other-child")),
        (Some("other-child"), Some(stable)),
        (None, Some("auto")),
        (Some("default"), None),
        (Some("composer-2"), None),
        (None, Some("composer-alias")),
        (Some("shared-upstream"), None),
        (None, Some("unknown-model")),
        (Some("renamed"), None),
    ] {
        sequence += 1;
        let id = format!("conflict-{sequence}");
        let input = pb::InferenceStreamRequest {
            model_id: direct.map(str::to_owned),
            requested_model: nested.map(|name| selected(name, &[("effort", "high")])),
            ..Default::default()
        };
        send(&router, request, sequence, invoke(&id, input)).await;
        let message = next_message(&mut output).await;
        assert!(
            sent.is_empty(),
            "sent conflicting models {direct:?} / {nested:?}"
        );
        let Some(Server::InvocationEnd(end)) = message.message else {
            panic!("expected rejection of {direct:?} / {nested:?}");
        };
        assert_eq!(end.invocation_id, id);
        assert_eq!(end.error.unwrap().code, 3);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(store.llm_calls(1).await.unwrap().is_empty());
    let attempts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_call_attempts")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(attempts, 0);

    let accepted = [
        (None, None),
        (Some(stable), Some(stable)),
        (Some(slug.as_str()), Some(stable)),
        (Some(stable), Some("Composer 2")),
    ];
    for (direct, nested) in accepted {
        sequence += 1;
        let id = format!("accepted-{sequence}");
        let input = pb::InferenceStreamRequest {
            model_id: direct.map(str::to_owned),
            requested_model: nested.map(|name| selected(name, &[("effort", "low")])),
            ..Default::default()
        };
        send(&router, request, sequence, invoke(&id, input)).await;
        invocation_end(&mut output, &id).await;
        let body = sent.try_recv().unwrap();
        assert_eq!(body["model"], "shared-upstream");
        assert_eq!(body["reasoning_effort"].as_str(), nested.map(|_| "low"));
    }
    assert!(sent.is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let mut calls = store.llm_calls(10).await.unwrap();
    calls.sort_by_key(|call| call.provider_call_index);
    assert_eq!(calls.len(), accepted.len());
    for (index, call) in calls.iter().enumerate() {
        assert_eq!(call.provider_call_index, index as i64);
        assert_eq!(call.model_hash.as_deref(), Some(stable));
        let reason = if via_alias {
            SelectionReason::ClientAlias
        } else if index == 0 {
            SelectionReason::RunBinding
        } else {
            SelectionReason::InvocationModel
        };
        assert_eq!(call.selection_reason, Some(reason));
        assert_eq!(
            store.llm_call_attempts(&call.call_id).await.unwrap().len(),
            1
        );
    }
    inference.shutdown().await;
    server.abort();
    supplier.abort();
    store.close().await;
}

#[tokio::test]
async fn client_task_catalog_matches_the_published_slug_and_its_official_snapshot() {
    let (_directory, store) = temp_store().await;
    let model = store
        .create_model(&ModelConfigInput {
            display_name: "Composer 2".into(),
            ..model_input()
        })
        .await
        .unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    let request_id = "official-catalog-collision";
    send(
        &router,
        request_id,
        0,
        Client::RunRequest(run(&model.model_hash)),
    )
    .await;
    let mut output = subscribe(&router, request_id).await;
    let Some(Server::RunReady(ready)) = next_message(&mut output).await.message else {
        panic!("expected RunReady");
    };
    let policies = ready
        .prompt_model_metadata
        .unwrap()
        .subagent_model_config
        .unwrap()
        .models;
    let local_slug = format!("composer-2-{}", &model.model_hash[..6]);
    assert!(policies
        .iter()
        .any(|policy| policy.slug == local_slug && policy.advertised && policy.valid));
    assert!(policies
        .iter()
        .any(|policy| policy.slug == "composer-2" && policy.advertised && policy.valid));
    inference.catalog().remember_run_ready(
        [0; 32],
        vec![OfficialSlug {
            slug: "replacement-official-model".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: Vec::new(),
        }],
    );
    provider.push(vec![ModelEvent::Done(FinishReason::Stop)]);
    send(
        &router,
        request_id,
        1,
        invoke(
            "catalog-prompt",
            pb::InferenceStreamRequest {
                tools: vec![pb::InferenceAgentTool {
                    name: "Task".into(),
                    description: "Start an independent task".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ),
    )
    .await;
    invocation_end(&mut output, "catalog-prompt").await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model.model_id, model.model_hash);
    let description = &requests[0].prompt.tools[0].description;
    assert!(description.starts_with("Start an independent task"));
    assert!(description.contains(&format!("model=\"{local_slug}\"")));
    assert!(description.contains(&format!("hash=\"{}\"", model.model_hash)));
    assert!(!description.contains("model=\"composer-2\""));
    assert!(!description.contains("or the display name"));
    send(
        &router,
        request_id,
        2,
        Client::ResolveSubagentModels(pb::RunInferenceResolveSubagentModels {
            resolution_id: "published-and-resolved".into(),
            requested_models: vec![
                local_slug.clone(),
                "composer-2".into(),
                "replacement-official-model".into(),
            ],
        }),
    )
    .await;
    let Some(Server::SubagentModelsResolved(resolved)) = next_message(&mut output).await.message
    else {
        panic!("expected subagent model resolution");
    };
    assert_eq!(resolved.resolution_id, "published-and-resolved");
    assert_eq!(resolved.models[0].requested, local_slug);
    assert_eq!(
        resolved.models[0].resolved_slug.as_deref(),
        Some(model.model_hash.as_str())
    );
    assert_eq!(
        resolved.models[1].resolved_slug.as_deref(),
        Some("composer-2")
    );
    assert!(resolved.models[2].resolved_slug.is_none());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn client_task_alias_options_follow_the_canonical_child_without_overriding_explicit_options()
{
    let (_directory, store) = temp_store().await;
    let parent = store.create_model(&model_input()).await.unwrap();
    let child = store
        .create_model(&ModelConfigInput {
            model_id: "research-child-provider-model".into(),
            display_name: "Research Child".into(),
            ..model_input()
        })
        .await
        .unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    for (index, alias) in ["research-child", "Research Child"].into_iter().enumerate() {
        let parent_id = format!("alias-parent-{index}");
        let child_id = format!("canonical-child-{index}");
        let request = pb::RunInferenceRunRequest {
            requested_model: Some(selected(
                &parent.model_hash,
                &[("effort", "high"), ("fast", "false"), ("context", "200k")],
            )),
            subagent_model_overrides: vec![pb::RunInferenceSubagentModelOverride {
                subagent_type: "explore".into(),
                selection: Some(Selection::Model(selected(
                    alias,
                    &[("effort", "medium"), ("fast", "true"), ("context", "356k")],
                ))),
            }],
            ..run(&parent.model_hash)
        };
        send(&router, &parent_id, 0, Client::RunRequest(request)).await;
        send(
            &router,
            &child_id,
            0,
            Client::RunRequest(run(&child.model_hash)),
        )
        .await;
        let mut output = subscribe(&router, &child_id).await;
        assert!(matches!(
            next_message(&mut output).await.message,
            Some(Server::RunReady(_))
        ));
        let input = pb::InferenceStreamRequest {
            parent_request_id: Some(parent_id.clone()),
            subagent_type: Some("explore".into()),
            ..Default::default()
        };
        provider.push(vec![ModelEvent::Done(FinishReason::Stop)]);
        send(&router, &child_id, 1, invoke("inherited", input.clone())).await;
        invocation_end(&mut output, "inherited").await;
        let requests = provider.requests();
        assert_eq!(requests.len(), index * 2 + 1);
        let request = requests.last().unwrap();
        assert_eq!(request.model.model_id, child.model_hash);
        assert_eq!(request.model.reasoning.effort.as_deref(), Some("medium"));
        assert_eq!(request.model.latency, ModelLatency::Fast);
        assert_eq!(request.model.context_window_tokens, Some(356_000));
        provider.push(vec![ModelEvent::Done(FinishReason::Stop)]);
        send(
            &router,
            &child_id,
            2,
            invoke(
                "explicit",
                pb::InferenceStreamRequest {
                    requested_model: Some(selected(
                        &child.model_hash,
                        &[("effort", "low"), ("fast", "false"), ("context", "64k")],
                    )),
                    ..input
                },
            ),
        )
        .await;
        invocation_end(&mut output, "explicit").await;
        let requests = provider.requests();
        assert_eq!(requests.len(), index * 2 + 2);
        let request = requests.last().unwrap();
        assert_eq!(request.model.model_id, child.model_hash);
        assert_eq!(request.model.reasoning.effort.as_deref(), Some("low"));
        assert_eq!(request.model.latency, ModelLatency::FastDisabled);
        assert_eq!(request.model.context_window_tokens, Some(64_000));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}
