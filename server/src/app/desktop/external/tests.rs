use std::{net::Ipv4Addr, time::Duration};

use reqwest::{Client, RequestBuilder, StatusCode};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use crate::{app::DesktopGateway, store::Credentials};

mod catalog;
mod rejection;
mod streams;

const LIMIT: Duration = Duration::from_secs(5);

async fn open(directory: &tempfile::TempDir) -> DesktopGateway {
    DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap()
}

fn code() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LIMIT)
        .build()
        .unwrap()
}

async fn status(request: RequestBuilder) -> StatusCode {
    request.send().await.unwrap().status()
}

#[tokio::test]
async fn invalid_settings_and_occupied_ports_never_publish_a_listener() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = occupied.local_addr().unwrap().port();
    let occupied_err = gateway
        .configure_external_api(true, port, code())
        .await
        .unwrap_err();
    assert!(occupied_err
        .to_string()
        .contains("external port unavailable"));
    assert!(!gateway.external_api().await.unwrap().running);

    for (port, key) in [
        (1023, code()),
        (0, String::new()),
        (0, "   ".into()),
        (0, "a".repeat(31)),
        (0, "a".repeat(129)),
        (0, format!("{} {}", &code()[..16], &code()[..16])),
        (0, format!("{}=", code())),
        (0, format!("{}é", code())),
        (0, format!("{}\n{}x", &code()[..16], &code()[..16])),
    ] {
        assert!(gateway
            .configure_external_api(true, port, key)
            .await
            .is_err());
        let state = gateway.external_api().await.unwrap();
        assert!(!state.running && state.listening_port.is_none());
    }
    let maximum = format!("AZ09_-{}", "x".repeat(122));
    let active = gateway
        .configure_external_api(true, 0, maximum)
        .await
        .unwrap();
    assert!(
        active.enabled
            && active.running
            && !active.stopping
            && active.configured_port == 0
            && active.listening_port.is_some_and(|p| p >= 1024)
            && active.has_api_key
            && active.error.is_none()
    );
    gateway.close().await;
}

#[tokio::test]
async fn persistent_auto_start_preserves_key_and_rebinds_same_port_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let credentials = Credentials::fixture();
    let reopen = || {
        DesktopGateway::open_with_credentials(
            directory.path(),
            "test".into(),
            Default::default(),
            credentials.clone(),
        )
    };

    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let fixed_port = probe.local_addr().unwrap().port();
    drop(probe);

    let first_key = code();
    let gateway = reopen().await.unwrap();
    let started = gateway
        .configure_external_api(true, fixed_port, first_key.clone())
        .await
        .unwrap();
    assert_eq!(started.configured_port, fixed_port);
    assert_eq!(started.listening_port, Some(fixed_port));
    assert!(started.running && started.has_api_key && started.error.is_none());

    let http = client();
    let models = |port: u16| http.get(format!("http://127.0.0.1:{port}/byok/v1/models"));
    assert_eq!(
        status(models(fixed_port).bearer_auth(&first_key)).await,
        StatusCode::OK
    );
    assert_eq!(
        status(
            http.get(format!(
                "http://127.0.0.1:{fixed_port}/__byok-api__/api/models"
            ))
            .bearer_auth(&first_key)
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // Re-configuring on the exact same fixed_port with empty api_key preserves first_key and rebinds cleanly.
    let rebound = gateway
        .configure_external_api(true, fixed_port, String::new())
        .await
        .unwrap();
    assert_eq!(rebound.listening_port, Some(fixed_port));
    assert!(rebound.running && rebound.has_api_key);
    assert_eq!(
        status(models(fixed_port).bearer_auth(&first_key)).await,
        StatusCode::OK
    );

    // Rotating key on the same port stops old listener and serves new key immediately.
    let rotated_key = code();
    let rotated = gateway
        .configure_external_api(true, fixed_port, rotated_key.clone())
        .await
        .unwrap();
    assert_eq!(rotated.listening_port, Some(fixed_port));
    assert_eq!(
        status(models(fixed_port).bearer_auth(&first_key)).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(models(fixed_port).bearer_auth(&rotated_key)).await,
        StatusCode::OK
    );
    gateway.shutdown().await;

    // Reopening DesktopGateway auto-starts /byok/v1 on fixed_port with rotated_key.
    let reopened = reopen().await.unwrap();
    let auto_started = reopened.external_api().await.unwrap();
    assert_eq!(auto_started.configured_port, fixed_port);
    assert_eq!(auto_started.listening_port, Some(fixed_port));
    assert!(auto_started.enabled && auto_started.running && auto_started.error.is_none());
    assert_eq!(
        status(models(fixed_port).bearer_auth(&rotated_key)).await,
        StatusCode::OK
    );

    // Disabling with empty api_key stops listener while preserving the saved key.
    let disabled = reopened
        .configure_external_api(false, fixed_port, String::new())
        .await
        .unwrap();
    assert!(!disabled.enabled && !disabled.running && disabled.has_api_key);
    assert_eq!(disabled.listening_port, None);
    reopened.shutdown().await;

    // Reopening while disabled stays stopped, and re-enabling with empty key reuses rotated_key.
    let after_disable = reopen().await.unwrap();
    let idle = after_disable.external_api().await.unwrap();
    assert!(!idle.enabled && !idle.running && idle.has_api_key);
    let reenabled = after_disable
        .configure_external_api(true, 0, String::new())
        .await
        .unwrap();
    let dynamic_port = reenabled.listening_port.unwrap();
    assert_eq!(
        status(models(dynamic_port).bearer_auth(&rotated_key)).await,
        StatusCode::OK
    );
    after_disable.shutdown().await;
}

#[tokio::test]
async fn auto_start_port_conflict_and_credential_failure_record_error_without_failing_open() {
    let directory = tempfile::tempdir().unwrap();
    let credentials = Credentials::fixture();
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let conflict_port = probe.local_addr().unwrap().port();
    drop(probe);

    let key = code();
    let initial = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        credentials.clone(),
    )
    .await
    .unwrap();
    initial
        .configure_external_api(true, conflict_port, key)
        .await
        .unwrap();
    initial.shutdown().await;

    // 1. Port occupied during DesktopGateway::open -> open succeeds with error = "external port unavailable".
    let blocker = TcpListener::bind((Ipv4Addr::LOCALHOST, conflict_port))
        .await
        .unwrap();
    let blocked_gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        credentials,
    )
    .await
    .unwrap();
    let state = blocked_gateway.external_api().await.unwrap();
    assert!(state.enabled && !state.running && state.listening_port.is_none());
    assert_eq!(state.error.as_deref(), Some("external port unavailable"));
    blocked_gateway.shutdown().await;
    drop(blocker);

    // 2. Credential missing/unreadable during DesktopGateway::open -> open succeeds with error = Some(...).
    let empty_credentials = Credentials::fixture();
    let missing_cred_gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        empty_credentials,
    )
    .await
    .unwrap();
    let cred_state = missing_cred_gateway.external_api().await.unwrap();
    assert!(cred_state.enabled && !cred_state.running && cred_state.error.is_some());
    missing_cred_gateway.shutdown().await;
}

#[tokio::test]
async fn shared_invocation_budget_limits_authenticated_generation_but_not_the_catalog() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let key = code();
    let active = gateway
        .configure_external_api(true, 0, key.clone())
        .await
        .unwrap();
    let port = active.listening_port.unwrap();
    let client = client();
    let chat = || client.post(format!("http://127.0.0.1:{port}/byok/v1/chat/completions"));
    let generate = || {
        chat()
            .bearer_auth(&key)
            .json(&serde_json::json!({"model":"missing"}))
    };
    let budget = &gateway.budget.invocations;
    let permits = budget
        .try_acquire_many(budget.available_permits().try_into().unwrap())
        .unwrap();
    assert_eq!(status(chat().body("{")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(generate()).await, StatusCode::TOO_MANY_REQUESTS);
    let models = client
        .get(format!("http://127.0.0.1:{port}/byok/v1/models"))
        .bearer_auth(&key);
    assert_eq!(status(models).await, StatusCode::OK);
    drop(permits);
    assert_eq!(status(generate()).await, StatusCode::NOT_FOUND);
    assert!(gateway.control().calls(1).await.unwrap().is_empty());
    gateway.close().await;
}

#[tokio::test]
async fn explicit_stop_and_gateway_exit_release_authenticated_incomplete_uploads() {
    const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
    const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 ";

    for exiting in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let gateway = open(&directory).await;
        let key = code();
        let active = gateway
            .configure_external_api(true, 0, key.clone())
            .await
            .unwrap();
        let port = active.listening_port.unwrap();
        let address = (Ipv4Addr::LOCALHOST, port);
        let mut upload = TcpStream::connect(address).await.unwrap();
        let headers = format!(
            "POST /byok/v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Authorization: Bearer {key}\r\nContent-Type: application/json\r\n\
             Content-Length: 100\r\nExpect: 100-continue\r\n\r\n"
        );
        upload.write_all(headers.as_bytes()).await.unwrap();
        let mut interim = [0; CONTINUE.len()];
        timeout(LIMIT, upload.read_exact(&mut interim))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interim, CONTINUE);
        upload.write_all(b"{").await.unwrap();
        let stop_started = std::time::Instant::now();
        if exiting {
            timeout(LIMIT, gateway.close()).await.unwrap();
        } else {
            let stopped = timeout(
                LIMIT,
                gateway.configure_external_api(false, 0, String::new()),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(!stopped.running && stopped.listening_port.is_none());
            assert!(gateway.control().calls(1).await.unwrap().is_empty());
            gateway.close().await;
        }
        assert!(
            stop_started.elapsed() < Duration::from_secs(2),
            "incomplete upload shutdown should drain immediately without waiting for DRAIN timeout"
        );
        let mut response = [0; UNAVAILABLE.len()];
        timeout(LIMIT, upload.read_exact(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response, UNAVAILABLE);
        assert!(TcpStream::connect(address).await.is_err());
    }
}

#[tokio::test]
async fn failed_port_change_keeps_the_existing_listener_running_and_settings_intact() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let first_key = code();
    let started = gateway
        .configure_external_api(true, 0, first_key.clone())
        .await
        .unwrap();
    let first_port = started.listening_port.unwrap();

    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let blocked_port = occupied.local_addr().unwrap().port();
    let second_key = code();

    let error = gateway
        .configure_external_api(true, blocked_port, second_key)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("external port unavailable"));

    let state = gateway.external_api().await.unwrap();
    assert!(state.enabled && state.running);
    assert_eq!(state.configured_port, 0);
    assert_eq!(state.listening_port, Some(first_port));
    assert_eq!(
        status(
            client()
                .get(format!("http://127.0.0.1:{first_port}/byok/v1/models"))
                .bearer_auth(&first_key)
        )
        .await,
        StatusCode::OK
    );
    drop(occupied);
    gateway.close().await;
}
