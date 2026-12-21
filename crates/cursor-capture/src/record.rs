//! Unified streaming capture pipeline for both standalone proxy and desktop MITM.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http::HeaderMap;
use parking_lot::Mutex;

use crate::capture::{BodyCompleteness, CaptureBody, CapturedBody};
use crate::config::{DEFAULT_MAX_CAPTURE_BYTES, DEFAULT_MAX_FRAMES};
use crate::decode::{
    ConnectFrameDecoder, capture_limit, clamped_i32, decode_captured_content, decode_unary_request,
    decode_unary_response, decodes_unary_request, decodes_unary_response, decompress_payload,
    is_unary_proto_content_type, raw_hex, request_id_from_headers, streaming_request_message_type,
    streaming_response_message_type,
};
use crate::sink::CaptureSink;
use crate::store::{CaptureId, ExchangeStore, sorted_headers};
use crate::types::{
    Exchange, ExchangeRoute, ExchangeState, ExchangeSummary, FrameView, Payload, Result,
};

/// A capture store plus the background thread that writes to it.
#[derive(Clone, Debug)]
pub struct Recorder {
    store: ExchangeStore,
    sink: CaptureSink,
    limit: usize,
    max_frames: i32,
}

impl Recorder {
    /// Starts a recorder over `store` using default capture limits. The write
    /// thread stops when every clone of this recorder has been dropped.
    #[must_use]
    pub fn new(store: ExchangeStore) -> Self {
        Self::with_limits(store, DEFAULT_MAX_CAPTURE_BYTES, DEFAULT_MAX_FRAMES)
    }

    /// Starts a recorder over `store` with explicit body and frame limits.
    #[must_use]
    pub fn with_limits(store: ExchangeStore, max_capture_bytes: i32, max_frames: i32) -> Self {
        Self {
            store,
            sink: CaptureSink::start(),
            limit: capture_limit(max_capture_bytes),
            max_frames: max_frames.max(1),
        }
    }

    /// The store this recorder writes to.
    #[must_use]
    pub fn store(&self) -> &ExchangeStore {
        &self.store
    }

    /// Drops every captured exchange.
    ///
    /// # Errors
    ///
    /// Returns a database error when SQLite cannot delete the rows.
    pub fn clear(&self) -> Result<()> {
        self.store.clear()
    }

    /// Starts a streaming tee: creates the `Pending` exchange immediately,
    /// decodes streaming frames as chunks flow through `body`, and returns a
    /// [`Tee`] handle to attach the response or record a failure.
    pub fn tee_request<B>(&self, meta: TrafficMeta, body: B) -> (Tee, CaptureBody<B>)
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Display,
    {
        let request_content_type = header_value(&meta.request_headers, "content-type").to_owned();
        let request_codec = request_content_codec(&meta.path, &meta.request_headers);
        let request_id = request_id_from_headers(&meta.request_headers);
        let exchange = Exchange {
            summary: ExchangeSummary {
                id: String::new(),
                started_at: meta.started_at,
                method: meta.method,
                url: meta.url,
                host: meta.host,
                path: meta.path.clone(),
                status: None,
                state: ExchangeState::Pending,
                route: meta.route,
                duration_ms: 0,
                request_bytes: 0,
                response_bytes: 0,
                request_id,
                conversation_id: String::new(),
                request_kind: String::new(),
                response_kind: String::new(),
                frame_count: 0,
                error: None,
            },
            request: Payload {
                headers: sorted_headers(&meta.request_headers),
                content_type: request_content_type.clone(),
                content_codec: request_codec.clone(),
                ..Payload::default()
            },
            response: Payload::default(),
        };
        let id = self.store.create(exchange);
        let tee = Tee {
            inner: Arc::new(TeeInner {
                recorder: self.clone(),
                id: id.clone(),
                path: meta.path.clone(),
                request_done: AtomicBool::new(false),
                response_done: AtomicBool::new(false),
            }),
        };
        let target = BodyTarget {
            id,
            path: meta.path,
            content_type: request_content_type,
            codec: request_codec,
            side: Side::Request,
        };
        let wrapped = self.wrap_body(body, target, Arc::clone(&tee.inner));
        (tee, wrapped)
    }

    /// Waits until every queued record has been written. Tests use this to
    /// observe work the forwarding path only enqueues.
    pub fn flush(&self) {
        self.sink.flush();
    }

    fn wrap_body<B>(&self, body: B, target: BodyTarget, state: Arc<TeeInner>) -> CaptureBody<B>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Display,
    {
        let sink = self.sink.clone();
        let done_sink = sink.clone();
        // Decoding happens on the sink thread, never inside `poll_frame` or
        // `Drop`. The only work the forwarding path does is a bounded queue push.
        let decoder: Option<Arc<Mutex<ConnectFrameDecoder>>> = target
            .side
            .streaming_message_type(&target.path)
            .map(|message_type| {
                let store = self.store.clone();
                let frame_id = target.id.clone();
                let side = target.side;
                let sink = sink.clone();
                Arc::new(Mutex::new(ConnectFrameDecoder::new(
                    &message_type,
                    &target.codec,
                    self.max_frames,
                    move |frame| {
                        let job_store = store.clone();
                        let frame_id = frame_id.clone();
                        let record = move || {
                            job_store.update_transient(&frame_id, |exchange| {
                                side.record_frame(exchange, frame);
                            });
                        };
                        if !sink.submit(Box::new(record)) {
                            store.note_error("抓包队列已满，流式帧记录不完整");
                        }
                    },
                )))
            });
        let chunk_decoder = decoder.clone();
        let store = self.store.clone();
        CaptureBody::new(
            body,
            self.limit,
            move |chunk| {
                if let Some(decoder) = &chunk_decoder {
                    decoder.lock().write(chunk);
                }
            },
            move |captured| {
                // Decode, serialization and the SQLite write all run on the sink
                // thread; `Drop` only hands the job over. Duration is pinned
                // here so queue wait and decode cannot inflate the debug UI.
                let duration_ms = target.id.elapsed_ms();
                let job_store = store.clone();
                let job = move || {
                    if let Some(decoder) = decoder {
                        decoder.lock().close();
                    }
                    let progress = state.mark_side_done(target.side);
                    target.store(&job_store, captured, duration_ms, progress);
                };
                if !done_sink.submit(Box::new(job)) {
                    store.note_error("抓包队列已满，正文未写入数据库");
                }
            },
        )
    }
}

/// Identity of a request being teed.
#[derive(Debug, Clone)]
pub struct TrafficMeta {
    pub method: String,
    pub url: String,
    pub host: String,
    pub path: String,
    pub request_headers: HeaderMap,
    pub started_at: DateTime<Utc>,
    pub route: ExchangeRoute,
}

/// A live streaming capture handle returned by [`Recorder::tee_request`].
#[derive(Clone, Debug)]
pub struct Tee {
    inner: Arc<TeeInner>,
}

#[derive(Debug)]
struct TeeInner {
    recorder: Recorder,
    id: CaptureId,
    path: String,
    request_done: AtomicBool,
    response_done: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamProgress {
    PendingOtherSide,
    BothSidesDone,
}

impl TeeInner {
    fn mark_side_done(&self, side: Side) -> StreamProgress {
        let other_done = match side {
            Side::Request => {
                self.request_done.store(true, Ordering::Release);
                self.response_done.load(Ordering::Acquire)
            }
            Side::Response => {
                self.response_done.store(true, Ordering::Release);
                self.request_done.load(Ordering::Acquire)
            }
        };
        if other_done {
            StreamProgress::BothSidesDone
        } else {
            StreamProgress::PendingOtherSide
        }
    }
}

impl Tee {
    /// Transitions the exchange to `Streaming`, updates response headers and
    /// route attribution, and wraps the response body for incremental decoding.
    pub fn wrap_response<B>(
        &self,
        status: u16,
        headers: &HeaderMap,
        route: ExchangeRoute,
        body: B,
    ) -> CaptureBody<B>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Display,
    {
        let content_type = header_value(headers, "content-type").to_owned();
        let codec = response_content_codec(&self.inner.path, headers);
        let duration_ms = self.inner.id.elapsed_ms();
        let sorted = sorted_headers(headers);
        self.inner
            .recorder
            .store
            .update(&self.inner.id, |exchange| {
                exchange.summary.status = Some(status);
                exchange.summary.route = route;
                if exchange.summary.state != ExchangeState::Error {
                    exchange.summary.state = ExchangeState::Streaming;
                }
                exchange.summary.duration_ms = duration_ms;
                exchange.response.headers = sorted;
                exchange.response.content_type.clone_from(&content_type);
                exchange.response.content_codec.clone_from(&codec);
            });
        let target = BodyTarget {
            id: self.inner.id.clone(),
            path: self.inner.path.clone(),
            content_type,
            codec,
            side: Side::Response,
        };
        self.inner
            .recorder
            .wrap_body(body, target, Arc::clone(&self.inner))
    }

    /// Marks the exchange as failed with an upstream or proxy error.
    pub fn fail(&self, route: ExchangeRoute, error: &dyn std::fmt::Display) {
        let message = error.to_string();
        let duration_ms = self.inner.id.elapsed_ms();
        self.inner
            .recorder
            .store
            .update(&self.inner.id, |exchange| {
                exchange.summary.state = ExchangeState::Error;
                exchange.summary.route = route;
                exchange.summary.error = Some(message);
                exchange.summary.duration_ms = duration_ms;
            });
    }
}

/// Which half of the exchange a captured body belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Request,
    Response,
}

impl Side {
    /// The streaming decoder message type for this side's RPC.
    fn streaming_message_type(self, path: &str) -> Option<String> {
        match self {
            Self::Request => streaming_request_message_type(path),
            Self::Response => streaming_response_message_type(path),
        }
    }

    /// Whether a unary protobuf body on this side can be decoded.
    fn decodes_unary(self, path: &str) -> bool {
        match self {
            Self::Request => decodes_unary_request(path),
            Self::Response => decodes_unary_response(path),
        }
    }

    /// The label used in the "body too large to decode" message.
    fn label(self) -> &'static str {
        match self {
            Self::Request => "请求",
            Self::Response => "响应",
        }
    }

    fn payload(self, exchange: &mut Exchange) -> &mut Payload {
        match self {
            Self::Request => &mut exchange.request,
            Self::Response => &mut exchange.response,
        }
    }

    /// Records one decoded Connect frame into the summary and payload.
    fn record_frame(self, exchange: &mut Exchange, frame: FrameView) {
        let is_end_stream = frame.kind == FrameView::KIND_END_STREAM;
        match self {
            Self::Request => {
                if !frame.kind.is_empty() && !is_end_stream {
                    exchange.summary.request_kind.clone_from(&frame.kind);
                }
                if !frame.request_id.is_empty() {
                    exchange.summary.request_id.clone_from(&frame.request_id);
                }
                exchange.request.frames.push(frame);
            }
            Self::Response => {
                if !frame.kind.is_empty() && !is_end_stream {
                    exchange.summary.response_kind.clone_from(&frame.kind);
                }
                if let Some(error) = &frame.error {
                    exchange.response.decode_error = Some(error.clone());
                }
                exchange.response.frames.push(frame);
                exchange.summary.frame_count = clamped_i32(exchange.response.frames.len());
            }
        }
    }

    /// Writes one finished body into the exchange's summary and payload.
    fn publish_body(
        self,
        exchange: &mut Exchange,
        decoded: &DecodedSide,
        finished: &FinishedBody<'_>,
        duration_ms: i64,
        progress: StreamProgress,
    ) {
        let raw_hex = raw_hex(finished.bytes);
        match self {
            Self::Request => {
                exchange.summary.request_bytes = finished.size;
                if !decoded.kind.is_empty() {
                    exchange.summary.request_kind.clone_from(&decoded.kind);
                }
                if !decoded.request_id.is_empty() {
                    exchange.summary.request_id.clone_from(&decoded.request_id);
                }
                if !decoded.conversation_id.is_empty() {
                    exchange
                        .summary
                        .conversation_id
                        .clone_from(&decoded.conversation_id);
                }
            }
            Self::Response => {
                exchange.summary.response_bytes = finished.size;
                if !decoded.kind.is_empty() {
                    exchange.summary.response_kind.clone_from(&decoded.kind);
                }
                exchange.summary.duration_ms = duration_ms;
            }
        }
        if progress == StreamProgress::BothSidesDone
            && exchange.summary.state != ExchangeState::Error
        {
            exchange.summary.state = ExchangeState::Completed;
        }
        let is_json = !decoded.json.is_empty();
        let language = if decoded.language.is_empty() && is_json {
            "json"
        } else {
            decoded.language.as_str()
        };
        let payload = self.payload(exchange);
        payload.size = finished.size;
        payload.raw_hex = raw_hex;
        payload.raw_truncated = finished.completeness == BodyCompleteness::Truncated;
        if is_json {
            payload.decoded_json.clone_from(&decoded.json);
            language.clone_into(&mut payload.decoded_lang);
        }
        if let Some(err) = &finished.decode_error {
            payload.decode_error = Some(err.clone());
        }
    }
}

/// What a finished body is decoded against, fixed when the body was wrapped.
struct BodyTarget {
    id: CaptureId,
    path: String,
    content_type: String,
    codec: String,
    side: Side,
}

/// One finished capture, ready to be written into the exchange.
#[derive(Debug)]
struct FinishedBody<'a> {
    size: i64,
    bytes: &'a [u8],
    completeness: BodyCompleteness,
    decode_error: Option<String>,
}

/// The decoded view of one captured body, as the debug UI shows it.
#[derive(Debug, Default)]
struct DecodedSide {
    json: String,
    language: String,
    kind: String,
    request_id: String,
    conversation_id: String,
}

impl BodyTarget {
    fn store(
        self,
        store: &ExchangeStore,
        captured: CapturedBody,
        duration_ms: i64,
        progress: StreamProgress,
    ) {
        let CapturedBody {
            bytes,
            size,
            completeness,
            end,
        } = captured;
        let (decoded, decode_error) = self.decode(&bytes, completeness);
        let read_error = end.error();
        let finished = FinishedBody {
            size,
            bytes: &bytes,
            completeness,
            decode_error,
        };
        store.update(&self.id, |exchange| {
            self.side
                .publish_body(exchange, &decoded, &finished, duration_ms, progress);
            if let Some(err) = read_error {
                exchange.summary.state = ExchangeState::Error;
                exchange.summary.error = Some(err);
                exchange.summary.duration_ms = duration_ms;
            }
        });
    }

    /// Decodes one body, returning the view to show plus the reason it is
    /// incomplete when decoding failed.
    fn decode(
        &self,
        bytes: &[u8],
        completeness: BodyCompleteness,
    ) -> (DecodedSide, Option<String>) {
        // A truncated body cannot be decoded cleanly as protobuf or JSON, so
        // report the capture cap instead of a parse failure on half a message.
        if completeness == BodyCompleteness::Truncated {
            return (
                DecodedSide::default(),
                Some(format!(
                    "{}正文超过抓取上限，无法完整解码",
                    self.side.label()
                )),
            );
        }
        let proto =
            self.side.decodes_unary(&self.path) && is_unary_proto_content_type(&self.content_type);
        if !proto {
            let content = decode_captured_content(bytes, &self.content_type, &self.codec);
            return (
                DecodedSide {
                    json: content.text,
                    language: content.language,
                    ..DecodedSide::default()
                },
                content.error,
            );
        }
        let decompressed = if self.codec.is_empty() || self.codec.eq_ignore_ascii_case("identity") {
            None
        } else {
            match decompress_payload(bytes, &self.codec) {
                Ok(decoded) => Some(decoded),
                Err(err) => return (DecodedSide::default(), Some(err.to_string())),
            }
        };
        decode_protobuf(
            self.side,
            &self.path,
            decompressed.as_deref().unwrap_or(bytes),
        )
    }
}

fn decode_protobuf(side: Side, path: &str, payload: &[u8]) -> (DecodedSide, Option<String>) {
    match side {
        Side::Request => {
            let decoded = decode_unary_request(path, payload);
            (
                DecodedSide {
                    json: decoded.json,
                    kind: decoded.kind,
                    request_id: decoded.request_id,
                    conversation_id: decoded.conversation_id,
                    language: String::new(),
                },
                decoded.error,
            )
        }
        Side::Response => match decode_unary_response(path, payload) {
            Ok(decoded) => (
                DecodedSide {
                    json: decoded.json,
                    kind: decoded.kind,
                    ..DecodedSide::default()
                },
                None,
            ),
            Err(err) => (DecodedSide::default(), Some(err.to_string())),
        },
    }
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default()
}

fn request_content_codec(path: &str, headers: &HeaderMap) -> String {
    let name = if streaming_request_message_type(path).is_some() {
        "connect-content-encoding"
    } else {
        "content-encoding"
    };
    header_value(headers, name).to_owned()
}

fn response_content_codec(path: &str, headers: &HeaderMap) -> String {
    if streaming_response_message_type(path).is_some() {
        return header_value(headers, "connect-content-encoding").to_owned();
    }
    if !decodes_unary_response(path) {
        let codec = header_value(headers, "connect-content-encoding");
        if !codec.is_empty() {
            return codec.to_owned();
        }
    }
    header_value(headers, "content-encoding").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http::{HeaderValue, Method, Request};
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    #[tokio::test]
    async fn tee_round_trips_a_json_exchange_and_pins_duration() {
        let store = ExchangeStore::memory(200);
        let recorder = Recorder::new(store.clone());
        let mut request_headers = HeaderMap::new();
        request_headers.insert("content-type", HeaderValue::from_static("application/json"));
        request_headers.insert("authorization", HeaderValue::from_static("secret"));
        request_headers.insert("x-request-id", HeaderValue::from_static("req-json-1"));
        let mut response_headers = HeaderMap::new();
        response_headers.insert("content-type", HeaderValue::from_static("application/json"));
        let meta = TrafficMeta {
            method: Method::POST.to_string(),
            url: "https://api2.cursor.sh/echo".into(),
            host: "api2.cursor.sh".into(),
            path: "/echo".into(),
            request_headers,
            started_at: Utc::now(),
            route: ExchangeRoute::Local,
        };
        let (tee, request_body) =
            recorder.tee_request(meta, Body::from(br#"{"ping":true}"#.as_slice()));
        let _ = request_body.collect().await.unwrap();
        let response = tee.wrap_response(
            200,
            &response_headers,
            ExchangeRoute::Upstream,
            Body::from(br#"{"pong":true}"#.as_slice()),
        );
        let _ = response.collect().await.unwrap();
        recorder.flush();

        let exchanges = store.summaries("").unwrap();
        assert_eq!(exchanges.len(), 1, "{exchanges:?}");
        assert_eq!(exchanges[0].status, Some(200));
        assert_eq!(exchanges[0].path, "/echo");
        assert_eq!(exchanges[0].route, ExchangeRoute::Upstream);
        assert_eq!(exchanges[0].request_id, "req-json-1");
        let first_duration = exchanges[0].duration_ms;
        std::thread::sleep(std::time::Duration::from_millis(80));
        recorder.flush();
        assert_eq!(store.summaries("").unwrap()[0].duration_ms, first_duration);

        let detail = store.get(&exchanges[0].id).unwrap().unwrap();
        assert!(
            detail
                .request
                .headers
                .iter()
                .any(|header| header.name == "authorization" && header.value == "[已隐藏]"),
            "{:?}",
            detail.request.headers
        );
        assert!(
            detail.request.decoded_json.contains("ping"),
            "{}",
            detail.request.decoded_json
        );
        assert!(
            detail.response.decoded_json.contains("pong"),
            "{}",
            detail.response.decoded_json
        );
    }

    #[tokio::test]
    async fn persistent_store_is_shared_after_clear() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("capture.db");
        let store = ExchangeStore::persistent(&path, 200).unwrap();
        let recorder = Recorder::new(store.clone());
        let meta = TrafficMeta {
            method: "GET".into(),
            url: "https://api2.cursor.sh/ping".into(),
            host: "api2.cursor.sh".into(),
            path: "/ping".into(),
            request_headers: HeaderMap::new(),
            started_at: Utc::now(),
            route: ExchangeRoute::Local,
        };
        let (tee, req) = recorder.tee_request(meta, Body::empty());
        let _ = req.collect().await.unwrap();
        let resp = tee.wrap_response(204, &HeaderMap::new(), ExchangeRoute::Local, Body::empty());
        let _ = resp.collect().await.unwrap();
        recorder.flush();
        assert_eq!(store.summaries("").unwrap().len(), 1);
        recorder.clear().unwrap();
        assert_eq!(store.summaries("").unwrap().len(), 0);
        let reopened = ExchangeStore::persistent(&path, 200).unwrap();
        assert_eq!(reopened.summaries("").unwrap().len(), 0);
    }

    #[tokio::test]
    async fn debug_router_can_be_merged_and_serves_the_ui() {
        let store = ExchangeStore::memory(200);
        let app = axum::Router::new()
            .route("/ok", axum::routing::get(|| async { "ok" }))
            .merge(crate::debug_router(store.clone()));
        let ui = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/__debuger__/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ui.status(), http::StatusCode::OK);
        let html =
            String::from_utf8(ui.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(html.contains("Cursor 协议调试器"), "{html}");
        let status = app
            .oneshot(
                Request::builder()
                    .uri("/__debuger__/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let payload: serde_json::Value =
            serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(payload["running"], true);
        assert_eq!(payload["debugPath"], "/__debuger__/");
    }

    #[tokio::test]
    async fn tee_streams_run_inference_frames_before_completion() {
        let store = ExchangeStore::memory(200);
        let recorder = Recorder::new(store.clone());
        let meta = TrafficMeta {
            method: Method::POST.to_string(),
            url: "https://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE".into(),
            host: "api2.cursor.sh".into(),
            path: "/aiserver.v1.InferenceService/RunInferenceSSE".into(),
            request_headers: HeaderMap::new(),
            started_at: Utc::now(),
            route: ExchangeRoute::Local,
        };
        let (tee, req_body) = recorder.tee_request(meta, Body::empty());
        let _ = req_body.collect().await.unwrap();

        // Build one Connect frame holding an empty RunInferenceServerMessage.heartbeat (field 1 = 0a 00).
        let msg = [0x0a_u8, 0x00];
        let mut frame = vec![0x00_u8, 0x00, 0x00, 0x00, 0x02];
        frame.extend_from_slice(&msg);
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate_stream = Arc::clone(&gate);
        let stream = async_stream::stream! {
            yield Ok::<_, std::convert::Infallible>(Bytes::from(frame));
            gate_stream.notified().await;
            yield Ok::<_, std::convert::Infallible>(Bytes::from_static(&[0x02, 0x00, 0x00, 0x00, 0x02, b'{', b'}']));
        };
        let mut resp = tee.wrap_response(
            200,
            &HeaderMap::new(),
            ExchangeRoute::Local,
            Body::from_stream(stream),
        );
        // Immediately after wrap_response, state is Streaming.
        assert_eq!(
            store.get("1").unwrap().unwrap().summary.state,
            ExchangeState::Streaming
        );
        // Read first Connect frame while stream is still open.
        let _ = http_body_util::BodyExt::frame(&mut resp)
            .await
            .unwrap()
            .unwrap();
        recorder.flush();
        let mid = store.get("1").unwrap().unwrap();
        assert_eq!(mid.summary.state, ExchangeState::Streaming);
        assert_eq!(mid.response.frames.len(), 1);
        assert_eq!(mid.response.frames[0].kind, "heartbeat");

        gate.notify_one();
        let _ = resp.collect().await.unwrap();
        recorder.flush();
        let done = store.get("1").unwrap().unwrap();
        assert_eq!(done.summary.state, ExchangeState::Completed);
        assert_eq!(done.response.frames.len(), 2);
        assert!(done.response.frames[1].end_stream);
    }

    #[tokio::test]
    async fn clear_discards_in_flight_pre_clear_captures() {
        let store = ExchangeStore::memory(200);
        let recorder = Recorder::new(store.clone());

        let stale_meta = TrafficMeta {
            method: Method::POST.to_string(),
            url: "https://api2.cursor.sh/stale-stream".into(),
            host: "api2.cursor.sh".into(),
            path: "/stale-stream".into(),
            request_headers: HeaderMap::new(),
            started_at: Utc::now(),
            route: ExchangeRoute::Local,
        };
        let (stale_tee, stale_req) = recorder.tee_request(stale_meta, Body::from("req"));
        let _ = stale_req.collect().await.unwrap();

        recorder.clear().unwrap();

        let stale_resp = stale_tee.wrap_response(
            200,
            &HeaderMap::new(),
            ExchangeRoute::Local,
            Body::from("resp"),
        );
        let _ = stale_resp.collect().await.unwrap();

        let fresh_meta = TrafficMeta {
            method: "GET".into(),
            url: "https://api2.cursor.sh/fresh".into(),
            host: "api2.cursor.sh".into(),
            path: "/fresh".into(),
            request_headers: HeaderMap::new(),
            started_at: Utc::now(),
            route: ExchangeRoute::Upstream,
        };
        let (fresh_tee, fresh_req) = recorder.tee_request(fresh_meta, Body::empty());
        let _ = fresh_req.collect().await.unwrap();
        let fresh_resp = fresh_tee.wrap_response(
            200,
            &HeaderMap::new(),
            ExchangeRoute::Upstream,
            Body::from("fresh"),
        );
        let _ = fresh_resp.collect().await.unwrap();
        recorder.flush();

        let summaries = store.summaries("").unwrap();
        assert_eq!(summaries.len(), 1, "{summaries:?}");
        assert_eq!(summaries[0].path, "/fresh");
        assert_eq!(summaries[0].route, ExchangeRoute::Upstream);
    }

    #[tokio::test]
    async fn tee_preserves_wire_size_and_truncation_past_capture_limit() {
        let store = ExchangeStore::memory(200);
        let recorder = Recorder::new(store.clone());
        let limit = capture_limit(DEFAULT_MAX_CAPTURE_BYTES);
        let total_len = limit + 1;

        let mut request_headers = HeaderMap::new();
        request_headers.insert("content-type", HeaderValue::from_static("application/json"));
        let mut response_headers = HeaderMap::new();
        response_headers.insert("content-type", HeaderValue::from_static("application/json"));

        // An oversized JSON array whose prefix up to `limit` is invalid JSON without its closing `]`.
        let mut oversized = vec![b'['; total_len];
        oversized[0] = b'[';
        oversized[1..total_len - 1].fill(b'1');
        oversized[total_len - 1] = b']';
        let expected_size = i64::try_from(total_len).unwrap();

        let meta = TrafficMeta {
            method: Method::POST.to_string(),
            url: "https://api2.cursor.sh/large".into(),
            host: "api2.cursor.sh".into(),
            path: "/large".into(),
            request_headers,
            started_at: Utc::now(),
            route: ExchangeRoute::Upstream,
        };
        let (tee, request_body) = recorder.tee_request(meta, Body::from("{\"ok\":true}"));
        let _ = request_body.collect().await.unwrap();
        let response = tee.wrap_response(
            200,
            &response_headers,
            ExchangeRoute::Upstream,
            Body::from(oversized),
        );
        let forwarded = response.collect().await.unwrap().to_bytes();
        assert_eq!(forwarded.len(), total_len);

        recorder.flush();
        let summaries = store.summaries("").unwrap();
        assert_eq!(summaries.len(), 1, "{summaries:?}");
        assert_eq!(summaries[0].response_bytes, expected_size);

        let detail = store.get(&summaries[0].id).unwrap().unwrap();
        assert_eq!(detail.response.size, expected_size);
        assert!(detail.response.raw_truncated);
        assert_eq!(detail.response.raw_hex.len(), limit * 2);
        assert_eq!(
            detail.response.decode_error.as_deref(),
            Some("响应正文超过抓取上限，无法完整解码")
        );
    }
}
