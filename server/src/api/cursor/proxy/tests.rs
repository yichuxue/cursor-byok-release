use std::{
    io::Write,
    sync::{Arc, Mutex},
};

use axum::{http::StatusCode, response::IntoResponse, Router};
use tokio::net::TcpListener;
use tracing::instrument::WithSubscriber;

use super::*;
use crate::{
    network::NetworkClients,
    store::{ProxyMode, ProxySettingsInput, Store},
};

const REQUEST: &str = "/Example/Call?value=private-query&encoded=a%2Fb";

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logs {
    fn capture(&self) -> (tracing::subscriber::DefaultGuard, tracing::Dispatch) {
        let background = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .with_max_level(tracing::level_filters::LevelFilter::OFF)
                .finish(),
        );
        let writer = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        (tracing::subscriber::set_default(subscriber), background)
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

async fn local_client(directory: &tempfile::TempDir) -> NetworkClients {
    let url = format!("sqlite://{}", directory.path().join("proxy.db").display());
    let store = Store::connect(&url).await.unwrap();
    store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://127.0.0.1:1".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    NetworkClients::new(store)
}

fn request() -> Request<Body> {
    Request::post(REQUEST).body(Body::empty()).unwrap()
}

#[tokio::test]
async fn query_reaches_the_service_but_not_the_success_log() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/private-base", listener.local_addr().unwrap());
    let echo = Router::new().fallback(|request: Request<Body>| async move {
        (StatusCode::ACCEPTED, request.uri().to_string())
    });
    let server = tokio::spawn(async move { axum::serve(listener, echo).await.unwrap() });
    let proxy = CursorProxy::cursor(local_client(&directory).await);
    let logs = Logs::default();
    let _capture = logs.capture();
    let uncaptured = Request::post("/Example/Other").body(Body::empty()).unwrap();
    let first = forward_to_service(&proxy, uncaptured, &address)
        .with_subscriber(tracing::Dispatch::none())
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    assert!(!logs.text().contains("status=202"));
    let response = forward_to_service(&proxy, request(), &address)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(body, format!("/private-base{REQUEST}"));
    server.abort();
    let text = logs.text();
    assert_eq!(text.matches("status=202").count(), 1);
    assert!(!text.contains("private-query"));
    assert!(!text.contains("private-base"));
}

#[tokio::test]
async fn connection_errors_and_retry_logs_never_include_upstream_urls() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/private-base", listener.local_addr().unwrap());
    let proxy = CursorProxy::with_upstream(local_client(&directory).await, address);
    drop(listener);
    let logs = Logs::default();
    let _capture = logs.capture();
    let stream_error = forward(Extension(proxy.clone()), request())
        .await
        .unwrap_err();
    let buffered_error = forward_buffered(&proxy, request()).await.err().unwrap();
    for error in [stream_error, buffered_error] {
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        assert!(text.contains("unavailable"));
        assert!(!text.contains("private-query"));
        assert!(!text.contains("private-base"));
        assert!(!text.contains("127.0.0.1"));
    }
    let text = logs.text();
    assert_eq!(text.matches("retrying buffered").count(), 1);
    assert!(text.contains("kind=\"connect\"") || text.contains("kind=\"timeout\""));
    assert!(!text.contains("private-query"));
    assert!(!text.contains("private-base"));
    assert!(!text.contains("127.0.0.1"));
}

#[tokio::test]
async fn forward_to_service_strips_cursor_credentials_for_non_cursor_hosts() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let echo = Router::new().fallback(|request: Request<Body>| async move {
        let auth = request.headers().contains_key(header::AUTHORIZATION);
        let cookie = request.headers().contains_key(header::COOKIE);
        let custom = request
            .headers()
            .get("x-tab-trace")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        (
            StatusCode::OK,
            format!("auth={auth};cookie={cookie};custom={custom}"),
        )
    });
    let server = tokio::spawn(async move { axum::serve(listener, echo).await.unwrap() });
    let proxy = CursorProxy::cursor(local_client(&directory).await);
    let request = Request::post("/aiserver.v1.AiService/StreamCpp")
        .header(header::AUTHORIZATION, "Bearer secret-cursor-jwt")
        .header(header::COOKIE, "WorkosCursorSessionToken=secret")
        .header("x-tab-trace", "keep-me")
        .body(Body::empty())
        .unwrap();
    let response = forward_to_service(&proxy, request, &address).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(body, "auth=false;cookie=false;custom=keep-me");
    server.abort();
}

#[test]
fn targets_cursor_host_only_accepts_https_cursor_domains() {
    assert!(targets_cursor_host("https://cursor.sh"));
    assert!(targets_cursor_host("https://api2.cursor.sh"));
    assert!(targets_cursor_host("https://API3.CURSOR.SH."));
    assert!(!targets_cursor_host("http://api2.cursor.sh"));
    assert!(!targets_cursor_host("https://evil-cursor.sh"));
    assert!(!targets_cursor_host("https://cursor.sh.evil.example"));
    assert!(!targets_cursor_host("http://127.0.0.1:8080"));
    assert!(!targets_cursor_host("not a url"));
}
