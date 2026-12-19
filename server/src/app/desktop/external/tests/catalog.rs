use axum::Router;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_util::task::AbortOnDropHandle;

use super::{client, code, open, status};
use crate::model::{ChannelInput, ProviderType};

const SHARED: &str = "prefix/group/chat";
const FIRST_ONLY: &str = "prefix/group/first";
const SECOND_ONLY: &str = "prefix/second";

async fn assert_catalog(client: &Client, origin: &str, key: &str, expected: &[&str]) {
    let response = client
        .get(format!("{origin}/models"))
        .bearer_auth(key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let catalog = response.json::<Value>().await.unwrap();
    let mut ids = catalog["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, expected);
}

async fn assert_conflict(client: &Client, origin: &str, key: &str) {
    for endpoint in ["chat/completions", "responses", "messages"] {
        let body = if endpoint == "responses" {
            json!({"model":SHARED, "input":"hello"})
        } else {
            json!({"model":SHARED, "messages":[{"role":"user","content":"hello"}],"max_tokens":32})
        };
        let request = client
            .post(format!("{origin}/{endpoint}"))
            .bearer_auth(key)
            .json(&body);
        assert_eq!(status(request).await, StatusCode::CONFLICT, "{endpoint}");
    }
}

#[tokio::test]
async fn disabling_a_model_or_its_last_grant_cannot_redirect_a_shared_public_name() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let control = gateway.control();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sent, received) = mpsc::unbounded_channel();
    let supplier = Router::new().fallback(move || async move {
        sent.send(()).unwrap();
        StatusCode::BAD_GATEWAY
    });
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(listener, supplier).await.unwrap()
    }));
    let channel = |name: &str| ChannelInput {
        id: None,
        name: name.into(),
        protocol: ProviderType::OpenAiChat,
        base_url: format!("http://{address}"),
        use_full_url: false,
        api_key: code(),
    };
    control
        .save_channel(channel("prefix/group"), &["chat".into(), "first".into()])
        .await
        .unwrap();
    let (_, models) = control.channel_catalog().await.unwrap();
    let first = models
        .iter()
        .find(|model| model.model_id == "chat")
        .unwrap();
    let channel_id = first.channel_id.as_deref().unwrap();
    let key = code();
    let active = gateway
        .configure_external_api(true, 0, key.clone())
        .await
        .unwrap();
    let origin = format!(
        "http://127.0.0.1:{}/byok/v1",
        active.listening_port.unwrap()
    );
    let client = client();
    assert_catalog(&client, &origin, &key, &[SHARED, FIRST_ONLY]).await;

    control
        .save_channel(channel("prefix"), &["group/chat".into(), "second".into()])
        .await
        .unwrap();
    assert_conflict(&client, &origin, &key).await;
    assert_catalog(&client, &origin, &key, &[FIRST_ONLY, SECOND_ONLY]).await;

    let shared_id = std::slice::from_ref(&first.model_hash);
    assert_eq!(
        control
            .set_channel_models_enabled(shared_id, false)
            .await
            .unwrap(),
        1
    );
    assert_conflict(&client, &origin, &key).await;
    assert_catalog(&client, &origin, &key, &[FIRST_ONLY, SECOND_ONLY]).await;

    assert_eq!(
        control
            .set_channel_models_enabled(shared_id, true)
            .await
            .unwrap(),
        1
    );
    sqlx::query("UPDATE channel_grants SET status = 'disabled' WHERE channel_id = ?")
        .bind(channel_id)
        .execute(gateway.store.pool())
        .await
        .unwrap();
    assert_conflict(&client, &origin, &key).await;
    assert_catalog(&client, &origin, &key, &[SECOND_ONLY]).await;
    for stream in [true, false] {
        for endpoint in ["chat/completions", "responses", "messages"] {
            let mut body = if endpoint == "responses" {
                json!({"input":"hello"})
            } else {
                json!({"messages":[{"role":"user","content":"hello"}],"max_tokens":32})
            };
            body["model"] = json!(FIRST_ONLY);
            body["stream"] = json!(stream);
            let request = client
                .post(format!("{origin}/{endpoint}"))
                .bearer_auth(&key)
                .json(&body);
            assert_eq!(status(request).await, StatusCode::FORBIDDEN, "{endpoint}");
        }
    }
    assert!(received.is_empty());
    assert!(control.calls(1).await.unwrap().is_empty());
    gateway.close().await;
}
