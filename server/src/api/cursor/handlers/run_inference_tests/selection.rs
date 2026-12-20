use super::*;
use pb::{
    run_inference_client_message::Message as Client,
    run_inference_server_message::Message as Server,
    run_inference_subagent_model_override::Selection,
};

fn selected(model: &str) -> pb::InferenceRequestedModel {
    pb::InferenceRequestedModel {
        model_id: model.into(),
        ..Default::default()
    }
}

fn run(parent: &str) -> pb::RunInferenceRunRequest {
    pb::RunInferenceRunRequest {
        conversation_id: "selection-conversation".into(),
        requested_model: Some(selected(parent)),
        ..Default::default()
    }
}

fn encoded(request_id: &str, sequence: i64, run: pb::RunInferenceRunRequest) -> Vec<u8> {
    bidi_append_bytes(
        request_id,
        sequence,
        pb::RunInferenceClientMessage {
            message: Some(Client::RunRequest(run)),
        }
        .encode_to_vec(),
    )
}

#[tokio::test]
async fn client_bidi_rejects_text_only_agent_selections_without_sending() {
    let (_directory, store) = temp_store().await;
    let parent = store.create_model(&model_input()).await.unwrap();
    let gemini = store
        .create_model(&ModelConfigInput {
            model_type: ModelType::Gemini,
            model_id: "gemini-text".into(),
            display_name: "Gemini Text".into(),
            ..model_input()
        })
        .await
        .unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    let hash6 = format!("gemini-text-{}", &gemini.model_hash[..6]);
    for identity in [
        gemini.model_hash.as_str(),
        "gemini-text",
        "Gemini Text",
        hash6.as_str(),
    ] {
        for placement in ["main", "selected", "override"] {
            let mut request = run(&parent.model_hash);
            match placement {
                "main" => request.requested_model = Some(selected(identity)),
                "selected" => request.selected_subagent_models.push(selected(identity)),
                _ => request
                    .subagent_model_overrides
                    .push(pb::RunInferenceSubagentModelOverride {
                        subagent_type: "explore".into(),
                        selection: Some(Selection::Model(selected(identity))),
                    }),
            }
            assert_eq!(
                append_raw_expect_status(&router, encoded("rejected-text", 0, request)).await,
                StatusCode::BAD_REQUEST
            );
            assert!(inference.route("rejected-text").is_none());
        }
    }
    assert!(provider.requests().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn client_bidi_rejects_unknown_explicit_subagent_destinations() {
    let (_directory, store) = temp_store().await;
    let parent = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    for identity in [
        "unknown-model",
        "",
        "inherit",
        "disabled",
        "plugin:unknown/provider/model",
        "plugin:",
    ] {
        let mut request = run(&parent.model_hash);
        request
            .subagent_model_overrides
            .push(pb::RunInferenceSubagentModelOverride {
                subagent_type: "explore".into(),
                selection: Some(Selection::Model(selected(identity))),
            });
        assert_eq!(
            append_raw_expect_status(&router, encoded("unknown-child", 0, request)).await,
            StatusCode::BAD_REQUEST
        );
        assert!(inference.route("unknown-child").is_none());
    }
    // Advisory `selected_subagent_models` tolerates stale/unknown picker entries without blocking.
    let mut picker_request = run(&parent.model_hash);
    picker_request
        .selected_subagent_models
        .push(selected("stale-disabled-byok-hash"));
    append_raw(&router, encoded("stale-picker-entry", 0, picker_request)).await;
    assert!(matches!(
        inference.route("stale-picker-entry"),
        Some(InferenceRoute::Local(_))
    ));
    assert!(provider.requests().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn client_bidi_rejects_duplicate_task_overrides_before_binding() {
    let (_directory, store) = temp_store().await;
    let parent = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    let request_id = "duplicate-task";
    let choices = [
        Selection::Disabled(true),
        Selection::Inherit(true),
        Selection::Model(selected(&parent.model_hash)),
        Selection::Model(selected("default")),
    ];
    let policy = |kind: &str, selection: &Selection| pb::RunInferenceSubagentModelOverride {
        subagent_type: kind.into(),
        selection: Some(selection.clone()),
    };
    for first in &choices {
        for second in &choices {
            let mut request = run(&parent.model_hash);
            request.subagent_model_overrides =
                vec![policy("explore", first), policy("explore", second)];
            assert_eq!(
                append_raw_expect_status(&router, encoded(request_id, 0, request)).await,
                StatusCode::BAD_REQUEST,
                "{first:?} followed by {second:?}"
            );
            assert!(inference.route(request_id).is_none());
        }
    }
    let mut request = run(&parent.model_hash);
    request.subagent_model_overrides = ["explore", "review", "generalPurpose", "custom"]
        .into_iter()
        .zip(&choices)
        .map(|(kind, selection)| policy(kind, selection))
        .collect();
    append_raw(&router, encoded(request_id, 0, request)).await;
    assert!(matches!(
        inference.route(request_id),
        Some(InferenceRoute::Local(_))
    ));
    assert!(store.llm_calls(1).await.unwrap().is_empty());
    assert!(provider.requests().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn client_bidi_rejects_unknown_plugin_parents_without_sending() {
    let (_directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    for identity in ["plugin:unknown/provider/model", "plugin:"] {
        assert_eq!(
            append_raw_expect_status(&router, encoded("unknown-plugin", 0, run(identity))).await,
            StatusCode::BAD_REQUEST
        );
        assert!(inference.route("unknown-plugin").is_none());
    }
    assert!(provider.requests().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn client_bidi_followup_rechecks_selection_before_processing_a_queued_invocation() {
    reject_followup(
        |request| {
            request
                .subagent_model_overrides
                .push(pb::RunInferenceSubagentModelOverride {
                    subagent_type: "explore".into(),
                    selection: Some(Selection::Model(selected("unknown-model"))),
                });
        },
        "neither configured locally nor in the official catalog",
    )
    .await;
}

#[tokio::test]
async fn client_bidi_rejects_another_handshake_without_rerouting_a_queued_invocation() {
    const DUPLICATE_RUN_REQUEST: &str = "RunInference permits only one RunRequest at sequence zero";
    reject_followup(
        |request| request.conversation_id = "another-conversation".into(),
        DUPLICATE_RUN_REQUEST,
    )
    .await;
    reject_followup(
        |request| {
            request.requested_model.as_mut().unwrap().parameters.push(
                pb::InferenceModelParameterValue {
                    id: "reasoning_effort".into(),
                    value: "high".into(),
                },
            );
        },
        DUPLICATE_RUN_REQUEST,
    )
    .await;
    reject_followup(
        |request| {
            request
                .subagent_model_overrides
                .push(pb::RunInferenceSubagentModelOverride {
                    subagent_type: "explore".into(),
                    selection: Some(Selection::Disabled(true)),
                });
        },
        DUPLICATE_RUN_REQUEST,
    )
    .await;
    reject_followup(|_| {}, DUPLICATE_RUN_REQUEST).await;
}

async fn reject_followup(
    change: impl FnOnce(&mut pb::RunInferenceRunRequest),
    expected_message: &str,
) {
    let (_directory, store) = temp_store().await;
    let parent = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    provider.push(vec![ModelEvent::Done(FinishReason::Stop)]);
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    let request_id = "followup-child";
    append_raw(&router, encoded(request_id, 0, run(&parent.model_hash))).await;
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
    let mut output = response.into_body().into_data_stream();
    assert!(matches!(
        next_message(&mut output).await.message,
        Some(Server::RunReady(_))
    ));
    let mut followup = run(&parent.model_hash);
    append_raw(&router, encoded(request_id, 0, followup.clone())).await;
    change(&mut followup);
    let invocation = pb::RunInferenceClientMessage {
        message: Some(Client::InvokeModel(pb::RunInferenceInvokeModel {
            invocation_id: "must-not-send".into(),
            request: Some(pb::InferenceStreamRequest {
                messages: vec![pb::InferenceCoreMessage {
                    role: 1,
                    content: Some(pb::inference_core_message::Content::Text(
                        "synthetic selection-boundary request".into(),
                    )),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    append_raw(
        &router,
        bidi_append_bytes(request_id, 2, invocation.encode_to_vec()),
    )
    .await;
    append_raw(&router, encoded(request_id, 1, followup)).await;
    let terminal = tokio::time::timeout(std::time::Duration::from_secs(3), output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frames = connect::decode_frames(&terminal).unwrap();
    assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
    let error: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
    assert_eq!(error["error"]["code"], "invalid_argument");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains(expected_message),
        "unexpected followup error: {error}"
    );
    assert!(output.next().await.is_none());
    assert!(provider.requests().is_empty());
    assert!(store.llm_calls(1).await.unwrap().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn client_bidi_keeps_official_identity_when_a_text_only_local_alias_collides() {
    let (_directory, store) = temp_store().await;
    store
        .create_model(&ModelConfigInput {
            model_type: ModelType::Gemini,
            model_id: "composer-2".into(),
            display_name: "composer-alias".into(),
            ..model_input()
        })
        .await
        .unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&inference);
    for identity in ["composer-2", "composer-alias", "auto"] {
        append_raw(&router, encoded(identity, 0, run(identity))).await;
        assert!(matches!(
            inference.route(identity),
            Some(InferenceRoute::Upstream(_))
        ));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    assert!(provider.requests().is_empty());
    inference.shutdown().await;
    server.abort();
    store.close().await;
}
