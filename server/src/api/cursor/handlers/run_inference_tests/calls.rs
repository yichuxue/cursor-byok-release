#[path = "calls/model_test.rs"]
mod model_test;
#[path = "calls/usage.rs"]
mod usage;

use super::*;
use crate::{
    control::ControlService, model::SelectionReason, network::NetworkClients,
    provider::ProviderRouter, Config,
};
use axum::{body::BodyDataStream, routing::post};
use pb::{
    inference_stream_response::Response as Part, run_inference_client_message::Message as Client,
    run_inference_server_message::Message as Server,
};
use tempfile::TempDir;

const TEXT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n";
const END: &str = concat!(
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n",
    "data: [DONE]\n\n",
);

struct Gateway {
    router: Router,
    control: ControlService,
    model: String,
    _data: TempDir,
}

impl Gateway {
    async fn new(supplier: Router) -> Self {
        Self::with_model(supplier, model_input()).await
    }

    async fn with_model(supplier: Router, input: ModelConfigInput) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, supplier).await.unwrap() });
        let (directory, store) = temp_store().await;
        let config = Config::desktop_in(directory.path().into()).unwrap();
        let clients = NetworkClients::new(store.clone());
        let provider = Arc::new(ProviderRouter::new(
            store.clone(),
            clients.clone(),
            config.provider_request_timeout,
            config.provider_stream_idle_timeout,
        ));
        let control = ControlService::in_directory(
            store.clone(),
            provider.clone(),
            clients,
            directory.path(),
        );
        let model = store
            .create_model(&ModelConfigInput { base_url, ..input })
            .await
            .unwrap();
        let (upstream, _hits, _server) = start_mock_upstream().await;
        let (router, _service) = router_with_upstream(store, provider, upstream);
        Self {
            router,
            control,
            model: model.model_hash,
            _data: directory,
        }
    }

    async fn begin(&self, request: &str) -> BodyDataStream {
        self.begin_with_model(request, &self.model).await
    }

    async fn begin_with_model(&self, request: &str, model: &str) -> BodyDataStream {
        self.send(
            request,
            0,
            Client::RunRequest(pb::RunInferenceRunRequest {
                conversation_id: "conversation".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: model.into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        )
        .await;
        self.subscribe(request).await
    }

    async fn subscribe(&self, request: &str) -> BodyDataStream {
        let response = self
            .router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        assert!(matches!(
            next_message(&mut stream).await.message,
            Some(Server::RunReady(_))
        ));
        stream
    }

    async fn send(&self, request: &str, seqno: i64, message: Client) {
        append(
            &self.router,
            request,
            seqno,
            pb::RunInferenceClientMessage {
                message: Some(message),
            },
        )
        .await;
    }
}

fn invoke(id: &str) -> Client {
    Client::InvokeModel(pb::RunInferenceInvokeModel {
        invocation_id: id.into(),
        request: Some(pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: 1,
                content: Some(pb::inference_core_message::Content::Text(id.into())),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn cancel(id: &str) -> Client {
    Client::CancelInvocation(pb::RunInferenceCancelInvocation {
        invocation_id: id.into(),
    })
}

async fn paused_supplier() -> (Gateway, CancellationToken, Arc<AtomicUsize>) {
    let finish = CancellationToken::new();
    let release = finish.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let received = hits.clone();
    let gateway = Gateway::new(Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            received.fetch_add(1, Ordering::SeqCst);
            let stream = async_stream::stream! {
                yield Ok::<_, std::convert::Infallible>(TEXT);
                release.cancelled().await;
                yield Ok("data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n");
                yield Ok(END);
            };
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }),
    ))
    .await;
    (gateway, finish, hits)
}

async fn first_text(stream: &mut BodyDataStream) -> String {
    loop {
        let Some(Server::InvocationResponse(response)) = next_message(stream).await.message else {
            panic!("expected text before the invocation ended");
        };
        assert_eq!(response.invocation_id, "original");
        if let Some(Part::TextPart(part)) = response.response.unwrap().response {
            return part.text;
        }
    }
}

async fn assert_stream_finished(stream: &mut BodyDataStream) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let last = stream.next().await.unwrap().unwrap();
        assert_eq!(last, connect::encode_end_stream());
        assert!(stream.next().await.is_none());
    })
    .await
    .expect("the stream did not close after its final frame");
}

#[tokio::test]
async fn reconnect_replays_the_first_delta_then_continues_without_resending() {
    let (gateway, finish, hits) = paused_supplier().await;
    let request = "reconnect";
    let mut original = gateway
        .begin_with_model(request, &model_input().display_name)
        .await;
    gateway.send(request, 1, invoke("original")).await;
    assert_eq!(first_text(&mut original).await, "hello");
    drop(original);

    let mut resumed = gateway.subscribe(request).await;
    assert_eq!(first_text(&mut resumed).await, "hello");
    gateway.send(request, 1, invoke("original")).await;
    finish.cancel();
    let mut suffix = String::new();
    loop {
        match next_message(&mut resumed).await.message.unwrap() {
            Server::InvocationResponse(response) => {
                assert_eq!(response.invocation_id, "original");
                if let Some(Part::TextPart(part)) = response.response.unwrap().response {
                    suffix.push_str(&part.text);
                }
            }
            Server::InvocationEnd(end) => {
                assert_eq!(end.invocation_id, "original");
                assert_eq!(end.error, None);
                break;
            }
            _ => panic!("unexpected response after reconnect"),
        }
    }
    assert_eq!(suffix, " world");
    gateway
        .send(request, 2, Client::FinishRun(Default::default()))
        .await;
    assert_stream_finished(&mut resumed).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.run_id, request);
    assert_eq!(calls[0].call.model_hash.as_ref(), Some(&gateway.model));
    assert_eq!(
        calls[0].call.selection_reason,
        Some(SelectionReason::ClientAlias)
    );
    assert_eq!(calls[0].call.status, "completed");
    assert_eq!(calls[0].call.output_tokens, Some(1));
}

#[tokio::test]
async fn finishing_a_run_does_not_disable_cancellation_after_disconnect() {
    let (gateway, _finish, hits) = paused_supplier().await;
    let request = "disconnect-while-draining";
    let mut stream = gateway.begin(request).await;
    gateway.send(request, 1, invoke("original")).await;
    assert_eq!(first_text(&mut stream).await, "hello");
    gateway
        .send(request, 2, Client::FinishRun(Default::default()))
        .await;
    tokio::task::yield_now().await;
    tokio::time::pause();
    drop(stream);
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    tokio::time::resume();
    let mut resumed = gateway.subscribe(request).await;
    assert_eq!(first_text(&mut resumed).await, "hello");
    let Some(Server::InvocationEnd(end)) = next_message(&mut resumed).await.message else {
        panic!("expected cancellation after the reconnect deadline");
    };
    assert_eq!(end.error.unwrap().code, 1);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.status, "cancelled");
}

#[tokio::test]
async fn cancelling_one_parallel_call_leaves_the_other_streaming_and_never_resends() {
    let (gateway, finish, hits) = paused_supplier().await;
    let request = "parallel";
    let mut stream = gateway.begin(request).await;
    gateway.send(request, 1, invoke("first")).await;
    gateway.send(request, 2, invoke("second")).await;
    let mut waiting = std::collections::HashSet::from(["first", "second"]);
    while !waiting.is_empty() {
        let Some(Server::InvocationResponse(response)) = next_message(&mut stream).await.message
        else {
            panic!("both calls must yield text before either one ends");
        };
        if let Some(Part::TextPart(part)) = response.response.unwrap().response {
            assert_eq!(part.text, "hello");
            assert!(waiting.remove(response.invocation_id.as_str()));
        }
    }
    gateway.send(request, 3, cancel("first")).await;
    let Some(Server::InvocationEnd(end)) = next_message(&mut stream).await.message else {
        panic!("missing cancellation");
    };
    assert_eq!(end.invocation_id, "first");
    assert_eq!(end.error.unwrap().code, 1);
    gateway.send(request, 4, invoke("first")).await;
    gateway.send(request, 5, cancel("first")).await;
    finish.cancel();
    loop {
        match next_message(&mut stream).await.message.unwrap() {
            Server::InvocationResponse(response) => assert_eq!(response.invocation_id, "second"),
            Server::InvocationEnd(end) => {
                assert_eq!(end.invocation_id, "second");
                assert_eq!(end.error, None);
                break;
            }
            _ => panic!("unexpected response"),
        }
    }
    gateway.send(request, 6, cancel("second")).await;
    gateway
        .send(request, 7, Client::FinishRun(Default::default()))
        .await;
    assert_stream_finished(&mut stream).await;
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let mut calls = gateway.control.calls(10).await.unwrap();
    calls.sort_by_key(|row| row.call.provider_call_index);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].call.status, "cancelled");
    assert_eq!(calls[1].call.status, "completed");
    assert_eq!(calls[1].call.output_tokens, Some(1));
}

#[tokio::test]
async fn a_model_test_timeout_is_recorded_as_an_error_not_a_manual_stop() {
    let started = CancellationToken::new();
    let received = started.clone();
    let gateway = Gateway::new(Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            received.cancel();
            std::future::pending::<StatusCode>().await
        }),
    ))
    .await;
    let test = gateway
        .control
        .test_model_with_cancel(&gateway.model, CancellationToken::new());
    let (result, ()) = tokio::join!(test, async {
        tokio::time::timeout(std::time::Duration::from_secs(3), started.cancelled())
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(46)).await;
        tokio::time::resume();
    });
    assert!(matches!(result, Err(crate::Error::Provider(_))));
    let calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.status, "error");
    assert_eq!(calls[0].call.error_kind.as_deref(), Some("timeout"));
}

#[tokio::test]
async fn a_model_test_without_a_valid_response_records_consumer_failure() {
    let gateway = Gateway::new(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                concat!(
                    "data: {\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":0}}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n",
                ),
            )
        }),
    ))
    .await;
    let result = gateway
        .control
        .test_model_with_cancel(&gateway.model, CancellationToken::new())
        .await;
    assert!(matches!(result, Err(crate::Error::Provider(_))));
    let calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.status, "error");
    assert_eq!(calls[0].call.error_kind.as_deref(), Some("provider"));
    assert_eq!(calls[0].call.finish_reason.as_deref(), Some("stop"));
    assert_eq!(calls[0].call.input_tokens, Some(5));
    assert_eq!(calls[0].call.output_tokens, Some(0));
    let attempts = gateway
        .control
        .call_attempts(&calls[0].call.call_id)
        .await
        .unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].error_kind.as_deref(), Some("provider"));
    assert_eq!(attempts[0].finish_reason.as_deref(), Some("stop"));
}

#[tokio::test]
async fn supplier_failures_are_not_cancellation_and_never_echo_the_response_body() {
    let gateway = Gateway::new(Router::new().route(
        "/v1/chat/completions",
        post(|| async { (StatusCode::BAD_GATEWAY, "supplier diagnostic text") }),
    ))
    .await;
    let mut stream = gateway.begin("failure").await;
    gateway.send("failure", 1, invoke("failed")).await;
    let Some(Server::InvocationEnd(end)) = next_message(&mut stream).await.message else {
        panic!("expected failure");
    };
    let error = end.error.unwrap();
    assert_eq!(end.invocation_id, "failed");
    assert_eq!(error.code, 13);
    assert!(!error.message.contains("supplier diagnostic text"));
    let calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.status, "error");
}

#[tokio::test]
async fn reused_client_ids_are_independent_and_share_the_model_test_log() {
    let hits = Arc::new(AtomicUsize::new(0));
    let received = hits.clone();
    let gateway = Gateway::new(Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            received.fetch_add(1, Ordering::SeqCst);
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                [TEXT, END].concat(),
            )
        }),
    ))
    .await;
    let test = gateway
        .control
        .test_model_with_cancel(&gateway.model, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(test.output, "hello");
    for request in ["model-test-client", "external-api:client"] {
        let mut stream = gateway.begin(request).await;
        gateway.send(request, 1, invoke("invoke-1")).await;
        let mut started = false;
        let mut text = String::new();
        loop {
            match next_message(&mut stream).await.message.unwrap() {
                Server::InvocationResponse(response) => {
                    assert_eq!(response.invocation_id, "invoke-1");
                    match response.response.unwrap().response.unwrap() {
                        Part::InvocationId(info) => {
                            assert_eq!(info.invocation_id, "invoke-1");
                            started = true;
                        }
                        Part::TextPart(part) => text.push_str(&part.text),
                        _ => {}
                    }
                }
                Server::InvocationEnd(end) => {
                    assert_eq!(end.invocation_id, "invoke-1");
                    assert_eq!(end.error, None);
                    break;
                }
                _ => panic!("unexpected response"),
            }
        }
        assert!(started);
        assert_eq!(text, "hello");
        gateway
            .send(request, 2, Client::FinishRun(Default::default()))
            .await;
    }
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    let calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls.iter().filter(|row| row.route == "model_test").count(),
        1
    );
    for row in &calls {
        assert_eq!(row.call.status, "completed");
        assert_eq!(row.call.output_tokens, Some(1));
        if row.route == "model_test" {
            assert_eq!(row.call.selection_reason, Some(SelectionReason::TestTarget));
        } else {
            assert_eq!(row.route, "cursor_inference");
            assert_eq!(row.call.selection_reason, Some(SelectionReason::RunBinding));
            assert_eq!(row.call.conversation_id, "conversation");
            assert_ne!(row.call.call_id, "invoke-1");
        }
        let detail = gateway.control.call(&row.call.call_id).await.unwrap();
        assert_eq!(detail.call.route, row.route);
        assert_eq!(detail.call.call.selection_reason, row.call.selection_reason);
    }
}
