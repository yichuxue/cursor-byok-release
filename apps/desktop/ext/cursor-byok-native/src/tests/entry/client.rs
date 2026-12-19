use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use cursor_server::cursor::protocol::{
    connect,
    proto::{aiserver::v1 as ai, inference as pb},
};
use nsh_testing::Headless;
use pb::{
    run_inference_client_message::Message as Client,
    run_inference_server_message::Message as Server,
};
use prost::Message;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

use super::{EngineContext, expect_editor_status, launch, launch_in, open_test_confirmation, quit};
use crate::{cursor_app, runtime::Runtime};

const LIMIT: Duration = Duration::from_secs(5);

fn base64url_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3f] as char);
        }
    }
    out
}

fn local_cursor_auth() -> HeaderValue {
    let header = base64url_no_pad(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = base64url_no_pad(
        &serde_json::to_vec(&serde_json::json!({
            "sub": "cursor-local-user",
            "email": "cursor@ai.com",
            "type": "session",
            "iss": "cursor-client",
            "scope": "openid profile email",
            "exp": 4070908800_u64
        }))
        .unwrap(),
    );
    HeaderValue::from_str(&format!("Bearer {header}.{payload}.cursor-local-user")).unwrap()
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModels {
    #[prost(string, repeated, tag = "1")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    models: Vec<AvailableModel>,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModel {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, optional, tag = "17")]
    client_display_name: Option<String>,
}

async fn discover(client: &reqwest::Client, base: &str) -> String {
    let response = client
        .post(format!("{base}/aiserver.v1.AiService/AvailableModels"))
        .header("content-type", "application/proto")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/proto");
    select_local(&response.bytes().await.unwrap())
}

fn select_local(bytes: &[u8]) -> String {
    let catalog = AvailableModels::decode(bytes).unwrap();
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.model_names.len(), 1);
    let mut selected = catalog
        .models
        .into_iter()
        .filter(|model| model.client_display_name.as_deref() == Some("local-chat"));
    let model = selected.next().expect("model saved in the desktop UI");
    assert!(selected.next().is_none());
    assert!(!model.name.is_empty());
    assert!(catalog.model_names.contains(&model.name));
    model.name
}

async fn activity(runtime: &Runtime) -> (bool, bool, usize) {
    let state = runtime.snapshot().await.unwrap();
    let calls = super::super::recorded_calls(runtime).await;
    assert_eq!(state.call_count, calls.len() as i64);
    (
        state.editor_inference_observed,
        state.editor_unsupported_mode,
        calls.len(),
    )
}

fn messages(model: String, conversation: &str, id: &str, text: &str) -> [Client; 3] {
    [
        Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: conversation.into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: model,
                ..Default::default()
            }),
            ..Default::default()
        }),
        Client::InvokeModel(pb::RunInferenceInvokeModel {
            invocation_id: id.into(),
            request: Some(pb::InferenceStreamRequest {
                messages: vec![pb::InferenceCoreMessage {
                    role: 1,
                    content: Some(pb::inference_core_message::Content::Text(text.into())),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }),
        Client::FinishRun(Default::default()),
    ]
}

fn encode_append(request: &ai::BidiRequestId, sequence: i64, message: Client) -> Vec<u8> {
    ai::BidiAppendRequest {
        request_id: Some(request.clone()),
        append_seqno: sequence,
        data_binary: pb::RunInferenceClientMessage {
            message: Some(message),
        }
        .encode_to_vec(),
        ..Default::default()
    }
    .encode_to_vec()
}

async fn connect_service(runtime: &Runtime) -> (reqwest::Client, String) {
    let port = runtime
        .gateway()
        .await
        .unwrap()
        .control()
        .ports()
        .await
        .unwrap()
        .service_port;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, local_cursor_auth());
    let client = reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LIMIT)
        .build()
        .unwrap();
    (client, format!("http://127.0.0.1:{port}"))
}

async fn unsupported_mode(runtime: &Runtime) {
    let (client, base) = connect_service(runtime).await;
    let response = client
        .post(format!("{base}/agent.v1.AgentService/RunSSE"))
        .header("content-type", "application/connect+proto")
        .body(
            connect::encode_message(&ai::BidiRequestId {
                request_id: "shared-request".into(),
            })
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let body = response.bytes().await.unwrap();
    let frames = connect::decode_frames(&body).unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
    let end: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
    assert_eq!(end["error"]["code"], "unimplemented");
}

async fn complete(runtime: &Runtime, request_id: &str) {
    let (client, base) = connect_service(runtime).await;
    let before = activity(runtime).await;
    let model = discover(&client, &base).await;
    assert_eq!(activity(runtime).await, before);
    let request = ai::BidiRequestId {
        request_id: request_id.into(),
    };
    let messages = messages(model, "shared-conversation", "shared-invocation", "hello");
    for (seqno, message) in messages.into_iter().enumerate() {
        let response = client
            .post(format!("{base}/aiserver.v1.BidiService/BidiAppend"))
            .header("content-type", "application/proto")
            .body(encode_append(&request, seqno as i64, message))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }
    let response = client
        .post(format!(
            "{base}/aiserver.v1.InferenceService/RunInferenceSSE"
        ))
        .header("content-type", "application/proto")
        .body(connect::encode_message(&request).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.bytes().await.unwrap();
    assert!(body.ends_with(&connect::encode_end_stream()));
    let mut frames = connect::decode_frames(&body).unwrap();
    frames.pop();
    let (_, payload) = frames.pop().unwrap();
    let message = pb::RunInferenceServerMessage::decode(payload).unwrap();
    let Some(Server::InvocationEnd(end)) = message.message else {
        panic!("expected a completed invocation before the stream closed");
    };
    assert_eq!(end.invocation_id, "shared-invocation");
    assert_eq!(end.error, None);
}

#[tokio::test]
async fn local_inference_tracks_unsupported_runsse_and_run_inference_until_editor_restart() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = super::super::desktop(&directory).await;
    let (url, mut requests) = super::super::provider(false).await;
    runtime
        .save_channel(
            super::super::draft(&url, "Local"),
            vec!["local-chat".into()],
        )
        .await
        .unwrap();

    unsupported_mode(&runtime).await;
    assert_eq!(activity(&runtime).await, (false, true, 0));

    complete(&runtime, "request-1").await;
    assert_eq!(requests.try_recv(), Ok(()));
    assert_eq!(activity(&runtime).await, (true, false, 1));
    let report = runtime.local_diagnostic_report().await.unwrap();
    assert_eq!(report["runtime"]["editor_inference_observed"], true);
    assert_eq!(report["runtime"]["editor_unsupported_mode"], false);
    assert_eq!(report["runtime"]["editor_connection"], "off");
    assert_eq!(report["capabilities"]["client_discovery_verified"], false);

    let (observe, updates) = cursor_app::observations();
    observe(vec![1]);
    runtime
        .attach_cursor_observer(cursor_app::Observer::simulated(updates))
        .await
        .unwrap();
    let (mut changes, _stop) = runtime.subscribe().unwrap();
    observe(Vec::new());
    tokio::time::timeout(LIMIT, changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(activity(&runtime).await, (false, false, 1));

    runtime.set_cursor_enabled(false, None).await.unwrap();
    let stopped = runtime.local_diagnostic_report().await.unwrap();
    assert_eq!(stopped["runtime"]["editor_connection"], "off");
    assert_eq!(stopped["runtime"]["editor_inference_observed"], false);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

fn expect_cursor_inference_source(app: &mut Headless) -> Result<(), String> {
    app.wait_for("overview-view-calls")?;
    app.press("overview-view-calls")?;
    app.wait_for("calls-filter-completed")?;
    app.press("calls-filter-completed")?;
    app.wait_until("Cursor inference in the request log", LIMIT, |screen| {
        let texts = screen.texts();
        texts
            .iter()
            .any(|text| text.ends_with(" · Cursor inference"))
            && !texts.iter().any(|text| text.ends_with(" · Agents Window"))
            && screen.count("role:tabpanel >> text:local-chat") == Ok(1)
    })
}

#[test]
fn desktop_entry_records_local_cursor_inference_calls_across_window_reopen_and_restart()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(super::super::provider(false));
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    expect_editor_status(&mut app, "Off")?;
    open_test_confirmation(&mut app, &url)?;
    app.press("settings-cancel")?;
    app.press("nav-overview")?;
    assert!(requests.is_empty());

    let runtime = slot.get().unwrap();
    server.block_on(complete(runtime, "entry-request"));
    assert_eq!(requests.try_recv(), Ok(()));
    assert_eq!(server.block_on(activity(runtime)), (true, false, 1));
    app.wait_until("local sample in the overview", LIMIT, |screen| {
        screen.shows("1 succeeded / 0 failed")
            && screen.shows("Prompt 18")
            && screen.shows("Output 5")
    })?;
    expect_cursor_inference_source(&mut app)?;
    assert!(app.shows("Completed"));
    assert!(app.shows("18"));
    assert!(app.shows("5"));

    app.press_window_close("main")?;
    assert!(!app.quit());
    app.reopen()?;
    expect_cursor_inference_source(&mut app)?;
    quit(app)?;
    drop(slot);

    let mut restarted = launch(&directory)?;
    expect_editor_status(&mut restarted, "Off")?;
    expect_cursor_inference_source(&mut restarted)?;
    quit(restarted)?;
    assert!(requests.is_empty());
    Ok(())
}
