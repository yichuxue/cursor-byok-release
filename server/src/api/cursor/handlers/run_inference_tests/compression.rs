use super::*;
use crate::{app::DesktopGateway, store::Credentials};
use flate2::{write::GzEncoder, Compression};
use futures_util::FutureExt;
use pb::{
    run_inference_client_message::Message as Client,
    run_inference_server_message::Message as Server,
};
use std::io::Write;
use tokio::sync::{mpsc, Semaphore};
use tokio_stream::wrappers::ReceiverStream;

const APPEND: &str = "/aiserver.v1.BidiService/BidiAppend";
const SUBSCRIBE: &str = "/aiserver.v1.InferenceService/RunInferenceSSE";
const REQUEST: &str = "compressed-request";

fn rewrite(upstream: Response) -> (Response, Arc<Semaphore>) {
    use crate::cursor::{
        inference::upstream_sse::UpstreamRewrite, services::official_catalog::OfficialCatalog,
    };

    let slots = Arc::new(Semaphore::new(1));
    let response = super::super::upstream_inference_response(
        upstream,
        UpstreamRewrite::new(vec![], OfficialCatalog::new(), [0; 32]),
        slots.clone().try_acquire_owned().unwrap(),
        None,
    );
    (response, slots)
}

fn assert_terminal_release(tail: std::io::Result<Bytes>, eof: bool, error: Option<&str>) {
    let (sender, receiver) = mpsc::channel(2);
    let first = connect::encode_message(&pb::RunInferenceServerMessage::default()).unwrap();
    sender.try_send(Ok(first.clone())).unwrap();
    sender.try_send(tail).unwrap();
    let open = (!eof).then_some(sender);
    let upstream = Response::new(Body::from_stream(ReceiverStream::new(receiver)));
    let (response, slots) = rewrite(upstream);
    let mut downstream = response.into_body().into_data_stream();
    let mut read = || {
        downstream
            .next()
            .now_or_never()
            .expect("must not wait for more upstream bytes")
            .unwrap()
            .unwrap()
    };
    assert_eq!(read(), first);
    assert_eq!(slots.available_permits(), 0);
    if let Some(sender) = &open {
        assert!(!sender.is_closed());
    }
    let terminal = read();
    if let Some(expected) = error {
        let frames = connect::decode_frames(&terminal).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let payload: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(payload["error"]["code"], "unavailable");
        assert!(payload["error"]["message"]
            .as_str()
            .unwrap()
            .contains(expected));
    } else {
        assert_eq!(terminal, connect::encode_end_stream());
    }
    assert_eq!(slots.available_permits(), 1);
    if let Some(sender) = open {
        assert!(sender.is_closed());
    }
    drop(downstream);
}

#[test]
fn upstream_end_releases_the_slot_and_body_before_the_next_poll() {
    assert_terminal_release(Ok(connect::encode_end_stream()), false, None);
}

#[test]
fn truncated_upstream_releases_the_slot_with_the_error_frame() {
    assert_terminal_release(Ok(Bytes::from_static(&[0, 0])), true, Some("truncated"));
}

#[test]
fn failed_rewrite_releases_the_slot_and_body_with_the_error_frame() {
    let invalid_gzip = Bytes::from_static(&[1, 0, 0, 0, 1, 0]);
    assert_terminal_release(Ok(invalid_gzip), false, Some("gzip"));
}

#[test]
fn failed_read_releases_the_slot_and_body_with_the_error_frame() {
    let failure = std::io::Error::other("private diagnostic");
    assert_terminal_release(Err(failure), false, Some("upstream stream interrupted"));
}

#[tokio::test]
async fn failed_upstream_streams_send_one_terminal_error_without_partial_frame_bytes() {
    let frame = connect::encode_message(&pb::RunInferenceServerMessage::default()).unwrap();
    for (tail, expected) in [
        (vec![], "missing Connect end stream"),
        (vec![0, 0, 0], "truncated Connect envelope"),
        (vec![0, 0, 0, 0, 2, 1], "truncated Connect payload"),
        (vec![0, 0xff, 0xff, 0xff, 0xff, 1], "size limit"),
        (vec![1, 0, 0, 0, 1, 0], "gzip"),
    ] {
        let chunks = std::iter::once(frame.clone())
            .chain(tail.into_iter().map(|byte| Bytes::from(vec![byte])));
        let upstream = Response::new(Body::from_stream(stream::iter(
            chunks.map(Ok::<_, std::io::Error>),
        )));
        let (response, _) = rewrite(upstream);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let frames = connect::decode_frames(&body).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], (0, Bytes::new()));
        assert_eq!(frames[1].0, connect::END_STREAM_FLAG);
        let terminal: serde_json::Value = serde_json::from_slice(&frames[1].1).unwrap();
        assert_eq!(terminal["error"]["code"], "unavailable");
        assert!(terminal["error"]["message"]
            .as_str()
            .unwrap()
            .contains(expected));
    }
}

#[tokio::test]
async fn upstream_read_failure_hides_transport_details_and_stops_before_more_body_bytes() {
    let upstream = Response::new(Body::from_stream(stream::iter([
        Ok(Bytes::from_static(&[0, 0, 0])),
        Err(std::io::Error::other("private diagnostic")),
        Ok(connect::encode_end_stream()),
    ])));
    let (response, _) = rewrite(upstream);
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let frames = connect::decode_frames(&body).unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
    let terminal: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
    assert_eq!(terminal["error"]["code"], "unavailable");
    assert_eq!(
        terminal["error"]["message"],
        "protocol error: upstream stream interrupted"
    );
}

#[tokio::test]
async fn upstream_terminal_and_http_errors_retain_their_original_bodies() {
    for (status, bytes) in [
        (StatusCode::OK, connect::encode_end_stream()),
        (
            StatusCode::TOO_MANY_REQUESTS,
            Bytes::from_static(b"limited"),
        ),
    ] {
        let upstream = Response::builder()
            .status(status)
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(Body::from(bytes.clone()))
            .unwrap();
        let (response, _) = rewrite(upstream);
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers().contains_key(header::CONTENT_LENGTH),
            !status.is_success()
        );
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap(),
            bytes
        );
    }
}

fn gzip(body: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(body).unwrap();
    encoder.finish().unwrap()
}

fn connect_gzip(message: &[u8]) -> Vec<u8> {
    let payload = gzip(message);
    let mut envelope = vec![connect::COMPRESSION_FLAG];
    envelope.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    envelope.extend_from_slice(&payload);
    envelope
}

async fn post(router: &Router, path: &str, encoding: &str, body: Vec<u8>) -> Response {
    router
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/proto")
                .header(header::CONTENT_ENCODING, encoding)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn setup(directory: &tempfile::TempDir) -> (DesktopGateway, Router, Vec<u8>) {
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "2.0.3".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let mut models = gateway
        .control()
        .create_models(&[model_input()])
        .await
        .unwrap();
    let message = pb::RunInferenceClientMessage {
        message: Some(Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "conversation".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: models.remove(0).model_hash,
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    let auth: header::HeaderValue = crate::local_app::local_cursor_authorization()
        .parse()
        .unwrap();
    let editor = gateway.cursor_router().layer(axum::middleware::map_request(
        move |mut request: Request<Body>| {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, auth.clone());
            std::future::ready(request)
        },
    ));
    let start = bidi_append_bytes(REQUEST, 0, message.encode_to_vec());
    (gateway, editor, start)
}

#[tokio::test]
async fn http_gzip_handshake_and_subscription_receive_run_ready() {
    let directory = tempfile::tempdir().unwrap();
    let (gateway, editor, start) = setup(&directory).await;
    let response = post(&editor, APPEND, "gzip", gzip(&start)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let subscription = connect::encode_message(&agent::BidiRequestId {
        request_id: REQUEST.into(),
    })
    .unwrap();
    let response = post(&editor, SUBSCRIBE, "gzip", gzip(&subscription)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    assert!(matches!(
        next_message(&mut stream).await.message,
        Some(Server::RunReady(_))
    ));
    assert!(!gateway.cursor_status().editor_inference_observed);
    assert!(gateway.control().calls(10).await.unwrap().is_empty());
    gateway.close().await;
}

#[tokio::test]
async fn subscription_checks_both_http_and_connect_decoded_sizes() {
    let directory = tempfile::tempdir().unwrap();
    let (gateway, editor, mut start) = setup(&directory).await;
    let padding = vec![0; 65536];
    prost::encoding::bytes::encode(99, &padding, &mut start);
    append_raw(&editor, connect_gzip(&start)).await;
    let subscription = agent::BidiRequestId {
        request_id: REQUEST.into(),
    }
    .encode_to_vec();
    let mut oversized = subscription.clone();
    prost::encoding::bytes::encode(99, &padding, &mut oversized);
    let response = post(&editor, SUBSCRIBE, "gzip", gzip(&oversized)).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let nested = gzip(&connect_gzip(&oversized));
    let response = post(&editor, SUBSCRIBE, "gzip", nested).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = post(&editor, SUBSCRIBE, "identity", connect_gzip(&subscription)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    assert!(matches!(
        next_message(&mut stream).await.message,
        Some(Server::RunReady(_))
    ));
    gateway.close().await;
}

#[tokio::test]
async fn invalid_or_oversized_compression_does_not_start_a_request() {
    let directory = tempfile::tempdir().unwrap();
    let (gateway, editor, mut start) = setup(&directory).await;
    let unsupported = post(&editor, APPEND, "unknown", start.clone()).await;
    assert_eq!(unsupported.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let corrupted = post(&editor, APPEND, "gzip", start.clone()).await;
    assert_eq!(corrupted.status(), StatusCode::BAD_REQUEST);
    let mut corrupt_frame = connect_gzip(&start);
    corrupt_frame[5] = 0;
    assert_eq!(
        append_raw_expect_status(&editor, corrupt_frame).await,
        StatusCode::BAD_REQUEST
    );
    let padding = vec![0; 32 * 1024 * 1024 + 65536];
    prost::encoding::bytes::encode(99, &padding, &mut start);
    drop(padding);
    let response = post(&editor, APPEND, "gzip", gzip(&start)).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        append_raw_expect_status(&editor, connect_gzip(&start)).await,
        StatusCode::BAD_REQUEST
    );
    assert!(!gateway.cursor_status().editor_inference_observed);
    assert!(gateway.control().calls(10).await.unwrap().is_empty());
    gateway.close().await;
}
