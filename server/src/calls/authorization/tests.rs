use std::{
    future::{poll_fn, Future},
    task::Poll,
    time::Duration,
};

use serde_json::json;
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    calls::external::native,
    model::{ChannelInput, ChannelSummary, NewLlmCall, ProviderType, SendState},
    provider::{CallRecorder, CallScope},
    store::{ModelBinding, Store},
    Error, Result,
};

const TIMEOUT: Duration = Duration::from_secs(5);

async fn setup(
    directory: &tempfile::TempDir,
) -> Result<(Store, ChannelSummary, ChannelSummary, TcpListener)> {
    let database = directory.path().join("authorization.db");
    let store = Store::connect(&format!("sqlite://{}", database.display())).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}/v1", listener.local_addr()?);
    let empty = std::collections::BTreeMap::new();
    for (name, key) in [("Fixture", "first-fixture"), ("Peer", "peer-fixture")] {
        store
            .save_channel_draft(
                ChannelInput {
                    id: None,
                    name: name.into(),
                    protocol: ProviderType::OpenAiChat,
                    base_url: base_url.clone(),
                    use_full_url: false,
                    api_key: key.into(),
                },
                &["model".into()],
                "",
                &empty,
            )
            .await?;
    }
    let mut channels = store.channel_catalog().await?.0.into_iter();
    let (a, b) = (channels.next().unwrap(), channels.next().unwrap());
    let (channel, peer) = if a.name == "Fixture" { (a, b) } else { (b, a) };
    Ok((store, channel, peer, listener))
}

async fn active_grant_id(store: &Store, channel_id: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT grant_id FROM channel_grants
         WHERE channel_id = ? AND status = 'enabled'
         ORDER BY grant_id DESC LIMIT 1",
    )
    .bind(channel_id)
    .fetch_one(store.pool())
    .await?)
}

fn call(binding: &ModelBinding) -> Result<NewLlmCall> {
    let (call, _) = native(
        &binding.config,
        &binding.config.request_url()?,
        &json!({"model": "model"}),
    );
    Ok(call)
}

async fn assert_not_sent(store: &Store, id: &str, grant_id: i64, kind: &str) -> Result<()> {
    let call = store.llm_call(id).await?.unwrap();
    assert_eq!(call.status, "error");
    assert_eq!(call.send_state, SendState::FailedBeforeSend);
    assert_eq!(call.error_kind.as_deref(), Some(kind));
    assert!(call.request_started_at_ms.is_none());
    let attempts = store.llm_call_attempts(id).await?;
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.channel_grant_id, Some(grant_id));
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert!(attempt.request_started_at_ms.is_none());
    assert!(attempt.http_status.is_none());
    assert!(attempt.total_tokens.is_none());
    Ok(())
}

#[tokio::test]
async fn dropping_the_key_writer_after_handoff_cannot_suppress_revocation_before_http() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let (store, channel, peer, listener) = setup(&directory).await?;
    let grant_id = active_grant_id(&store, &channel.id).await?;
    let binding = store.model_binding(&channel.models[0].id).await?.unwrap();
    let peer_binding = store.model_binding(&peer.models[0].id).await?.unwrap();
    let first = call(&binding)?;
    let id = first.call_id.clone();
    let scope = CallScope::default();
    let parallel = CallScope::default();
    let token = CancellationToken::new();
    let (recorder, key) = scope.start_model(&store, first, &binding, &token).await?;
    let (other, next) = parallel
        .start_model(&store, call(&peer_binding)?, &peer_binding, &token)
        .await?;
    assert!(key == "first-fixture" && next == "peer-fixture");
    let changes = store.call_changes.subscribe();
    let replacement = ChannelInput {
        id: Some(channel.id.clone()),
        name: channel.name.clone(),
        protocol: channel.protocol,
        base_url: channel.base_url.clone(),
        use_full_url: channel.use_full_url,
        api_key: "rotated-fixture".into(),
    };
    let models = ["model".to_owned()];
    let empty = std::collections::BTreeMap::new();
    let mut replace =
        Box::pin(store.save_channel_draft(replacement, &models, &channel.revision, &empty));
    assert!(store.pending_cancellations.is_empty());
    timeout(
        TIMEOUT,
        poll_fn(|context| {
            assert!(replace.as_mut().poll(context).is_pending());
            if store.pending_cancellations.is_empty() {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        }),
    )
    .await
    .unwrap();
    drop(replace);
    assert!(matches!(
        timeout(TIMEOUT, recorder.revocation()).await.unwrap(),
        Error::ModelRevoked
    ));
    assert!(changes.has_changed().unwrap());
    let new_grant_id = active_grant_id(&store, &channel.id).await?;
    assert_ne!(new_grant_id, grant_id);
    let client = reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .timeout(TIMEOUT)
        .build()?;
    let request = client
        .post(binding.config.request_url()?)
        .bearer_auth(key)
        .json(&json!({"model":"model"}));
    let error = CallRecorder::send_request(request, Some(&recorder))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ModelRevoked));
    recorder.failed(&error).await?;
    assert_not_sent(&store, &id, grant_id, "model_revoked").await?;
    assert_eq!(
        listener.into_std()?.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(futures_util::poll!(std::pin::pin!(other.revocation())).is_pending());
    assert!(!token.is_cancelled());
    parallel.cancel().await?;
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn unavailable_channel_key_is_one_unsent_attempt_until_replaced() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (store, channel, _, listener) = setup(&directory).await?;
    let grant_id = active_grant_id(&store, &channel.id).await?;
    sqlx::query("UPDATE channel_grants SET credential_ref = ? WHERE grant_id = ?")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(grant_id)
        .execute(store.pool())
        .await?;
    let binding = store.model_binding(&channel.models[0].id).await?.unwrap();
    let first = call(&binding)?;
    let id = first.call_id.clone();
    let token = CancellationToken::new();
    assert!(matches!(
        CallScope::default()
            .start_model(&store, first, &binding, &token)
            .await,
        Err(Error::CredentialsUnavailable)
    ));
    assert_not_sent(&store, &id, grant_id, "configuration").await?;
    assert_eq!(store.llm_calls(10).await?.len(), 1);

    let replacement = ChannelInput {
        id: Some(channel.id.clone()),
        name: channel.name.clone(),
        protocol: channel.protocol,
        base_url: channel.base_url.clone(),
        use_full_url: channel.use_full_url,
        api_key: "recovered-fixture".into(),
    };
    store
        .save_channel_draft(
            replacement,
            &["model".into()],
            &channel.revision,
            &std::collections::BTreeMap::new(),
        )
        .await?;
    let refreshed = store.model_binding(&channel.models[0].id).await?.unwrap();
    let next = CallScope::default();
    let (_, key) = next
        .start_model(&store, call(&refreshed)?, &refreshed, &token)
        .await?;
    assert!(key == "recovered-fixture");
    next.cancel().await?;
    assert_eq!(
        listener.into_std()?.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    store.close().await;
    Ok(())
}
