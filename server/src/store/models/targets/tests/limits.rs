use super::{accepts, ORIGIN};
use crate::{
    model::{ChannelInput, ProviderType},
    store::{ModelLimits, Store},
    Error, Result,
};

const CHAT: &str = "ch_first";
const MESSAGES: &str = "ch_second";
const MAX: u64 = i32::MAX as u64;

fn limits(context_window_tokens: Option<u64>, max_output_tokens: Option<u64>) -> ModelLimits {
    ModelLimits {
        context_window_tokens,
        max_output_tokens,
    }
}

async fn seeded(url: &str) -> Result<Store> {
    let store = Store::connect(url).await?;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, created_at_ms, updated_at_ms)
         VALUES ('chat', 'First', 'openai-chat', 'https://catalog.invalid:8443', 1, 4102444800000),
                ('messages', 'Second', 'anthropic', 'https://catalog.invalid:8443', 2, 4102444800000);
         INSERT INTO channel_models(model_hash, channel_id, model_id, selected, sort_order, created_at_ms)
         VALUES ('ch_first', 'chat', 'shared', 1, 7, 1), ('ch_second', 'messages', 'shared', 1, 3, 2);
         INSERT INTO channel_grants(channel_id, credential_ref, label)
         VALUES ('chat', '00000000-0000-4000-8000-000000000001', 'first'),
                ('chat', '00000000-0000-4000-8000-000000000002', 'second');",
    )
    .execute(store.pool())
    .await?;
    Ok(store)
}

async fn version(store: &Store, id: &str) -> Result<String> {
    Ok(store
        .channel_catalog()
        .await?
        .1
        .into_iter()
        .find(|model| model.model_hash == id)
        .unwrap()
        .test_version)
}

async fn assert_revoked(store: &Store, id: &str, version: &str) {
    assert!(matches!(
        store.model_limits(id, version).await,
        Err(Error::ModelRevoked)
    ));
    assert!(matches!(
        store
            .set_model_limits(id, version, ModelLimits::default())
            .await,
        Err(Error::ModelRevoked)
    ));
}

#[tokio::test]
async fn first_edit_keeps_identity_order_default_grants_and_in_flight_limits() -> Result<()> {
    let store = seeded("sqlite::memory:").await?;
    store.set_default_model_id(Some(CHAT)).await?;
    let (_, initial) = store.channel_catalog().await?;
    let target = &initial[1];
    assert_eq!(target.model_hash, CHAT);
    assert_eq!(target.model_id, initial[0].model_id);
    let previous = store
        .confirmed_model_binding(CHAT, &target.test_version, ORIGIN, true)
        .await?;
    assert!(previous.grant.is_some());
    let requested = limits(Some(128_000), Some(4_096));
    store
        .set_model_limits(CHAT, &target.test_version, requested)
        .await?;
    assert!(!accepts(&store, target, ORIGIN).await);
    assert_revoked(&store, CHAT, &target.test_version).await;
    let (_, current) = store.channel_catalog().await?;
    assert_eq!(current.len(), 2);
    assert_eq!(current[0].model_hash, MESSAGES);
    assert_eq!(current[0].test_version, initial[0].test_version);
    assert_eq!(current[1].model_hash, CHAT);
    assert!(current[1].is_default);
    assert!(accepts(&store, &current[1], ORIGIN).await);
    let (summaries, binding) = store.inference_catalog(|models| models.get(1)).await?;
    assert_eq!(summaries[0].context_window_tokens, None);
    assert_eq!(summaries[1].context_window_tokens, Some(128_000));
    let binding = binding.unwrap();
    assert_eq!(binding.config.context_window_tokens, Some(128_000));
    assert_eq!(binding.config.max_output_tokens(), Some(4_096));
    assert!(binding.grant == previous.grant);
    assert_eq!(previous.config.context_window_tokens, None);
    assert_eq!(previous.config.max_output_tokens(), None);
    drop(store.authorize_binding(&previous).await?);
    let unchanged = &current[1].test_version;
    store.set_model_limits(CHAT, unchanged, requested).await?;
    assert_eq!(store.model_limits(CHAT, unchanged).await?, requested);
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn switching_protocol_keeps_catalog_and_binding_limits_in_sync() -> Result<()> {
    let store = seeded("sqlite::memory:").await?;
    let requested = limits(Some(128_000), Some(4_096));
    store
        .set_model_limits(CHAT, &version(&store, CHAT).await?, requested)
        .await?;
    for (protocol, compatible) in [
        (ProviderType::Anthropic, false),
        (ProviderType::Gemini, false),
        (ProviderType::OpenAiResponses, true),
        (ProviderType::OpenAiChat, true),
    ] {
        let previous = version(&store, CHAT).await?;
        let channel = ChannelInput {
            id: Some("chat".into()),
            name: "First".into(),
            protocol,
            base_url: ORIGIN.into(),
            use_full_url: false,
            api_key: "fixture".into(),
        };
        store.save_channel(channel, &["shared".into()]).await?;
        assert_revoked(&store, CHAT, &previous).await;
        let current = version(&store, CHAT).await?;
        let result = store.model_limits(CHAT, &current).await;
        if compatible {
            assert_eq!(result?, requested);
        } else {
            assert!(matches!(result, Err(Error::Config(_))));
            assert!(matches!(
                store.set_model_limits(CHAT, &current, requested).await,
                Err(Error::Config(_))
            ));
        }
        let (summaries, binding) = store.inference_catalog(|models| models.get(1)).await?;
        let config = binding.unwrap().config;
        assert_eq!(config.model_hash, CHAT);
        assert_eq!(config.provider_type(), protocol);
        assert_eq!(config.context_window_tokens, compatible.then_some(128_000));
        assert_eq!(config.max_output_tokens(), compatible.then_some(4_096));
        assert_eq!(
            summaries[1].context_window_tokens,
            config.context_window_tokens
        );
    }
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn invalid_and_empty_edits_leave_a_new_channel_model_untouched() -> Result<()> {
    let store = seeded("sqlite::memory:").await?;
    let initial = version(&store, CHAT).await?;
    assert_revoked(&store, "unknown", &initial).await;
    assert_revoked(&store, MESSAGES, &initial).await;
    for invalid in [
        limits(Some(0), None),
        limits(None, Some(0)),
        limits(Some(MAX + 1), None),
        limits(None, Some(MAX + 1)),
        limits(Some(10), Some(11)),
    ] {
        assert!(matches!(
            store.set_model_limits(CHAT, &initial, invalid).await,
            Err(Error::Config(_))
        ));
    }
    let empty = ModelLimits::default();
    store.set_model_limits(CHAT, &initial, empty).await?;
    assert_eq!(store.model_limits(CHAT, &initial).await?, empty);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
        .fetch_one(store.pool())
        .await?;
    assert_eq!(count, 0);
    for valid in [limits(Some(1), Some(1)), limits(Some(MAX), Some(MAX))] {
        let current = version(&store, CHAT).await?;
        store.set_model_limits(CHAT, &current, valid).await?;
        let updated = version(&store, CHAT).await?;
        assert_ne!(current, updated);
        assert_eq!(store.model_limits(CHAT, &updated).await?, valid);
    }
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn output_options_block_limit_edits_across_openai_endpoints() -> Result<()> {
    let store = seeded("sqlite::memory:").await?;
    let saved = limits(Some(32_000), Some(1_024));
    store
        .set_model_limits(CHAT, &version(&store, CHAT).await?, saved)
        .await?;
    let current = version(&store, CHAT).await?;
    for name in ["max_completion_tokens", "max_tokens", "max_output_tokens"] {
        sqlx::query(
            "UPDATE model_configs SET openai_extra_params_enabled = 1,
                openai_extra_params_json = json_object(?, 32) WHERE model_hash = ?",
        )
        .bind(name)
        .bind(CHAT)
        .execute(store.pool())
        .await?;
        assert!(matches!(
            store.model_limits(CHAT, &current).await,
            Err(Error::Config(_))
        ));
        assert!(matches!(
            store
                .set_model_limits(CHAT, &current, ModelLimits::default())
                .await,
            Err(Error::Config(_))
        ));
    }
    sqlx::query("UPDATE model_configs SET openai_extra_params_enabled = 0 WHERE model_hash = ?")
        .bind(CHAT)
        .execute(store.pool())
        .await?;
    assert_eq!(store.model_limits(CHAT, &current).await?, saved);
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn concurrent_edits_and_reactivation_expire_old_drafts_across_restarts() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("sqlite://{}", directory.path().join("limits.db").display());
    let store = seeded(&url).await?;
    let initial = version(&store, MESSAGES).await?;
    let window = limits(Some(32_000), None);
    let output = limits(None, Some(512));
    let winner = match tokio::join!(
        store.set_model_limits(MESSAGES, &initial, window),
        store.set_model_limits(MESSAGES, &initial, output),
    ) {
        (Ok(()), Err(Error::ModelRevoked)) => window,
        (Err(Error::ModelRevoked), Ok(())) => output,
        _ => panic!("exactly one edit must commit"),
    };
    let saved = version(&store, MESSAGES).await?;
    let ids = [MESSAGES.to_owned()];
    assert_eq!(store.set_channel_models_enabled(&ids, false).await?, 1);
    assert_revoked(&store, MESSAGES, &saved).await;
    assert_eq!(store.set_channel_models_enabled(&ids, true).await?, 1);
    assert_revoked(&store, MESSAGES, &saved).await;
    let active = version(&store, MESSAGES).await?;
    store.close().await;

    let store = Store::connect(&url).await?;
    assert_eq!(store.model_limits(MESSAGES, &active).await?, winner);
    let empty = ModelLimits::default();
    store.set_model_limits(MESSAGES, &active, empty).await?;
    store.close().await;

    let store = Store::connect(&url).await?;
    assert_revoked(&store, MESSAGES, &active).await;
    let cleared = version(&store, MESSAGES).await?;
    assert_eq!(store.model_limits(MESSAGES, &cleared).await?, empty);
    let model = store.model(MESSAGES).await?.unwrap();
    assert_eq!(model.context_window_tokens, None);
    assert_eq!(model.max_output_tokens(), None);
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn anthropic_edits_keep_the_original_column_and_reject_ambiguous_overrides() -> Result<()> {
    let store = seeded("sqlite::memory:").await?;
    sqlx::query(
        "INSERT INTO model_configs(model_hash, model_id, display_name, tooltip_data, model_type,
           base_url, anthropic_max_tokens, created_at_ms, updated_at_ms)
         VALUES ('ch_second', 'shared', 'Custom', 'Custom', 'anthropic',
                 'https://catalog.invalid:8443', 256, 1, 1)",
    )
    .execute(store.pool())
    .await?;
    let original = version(&store, MESSAGES).await?;
    assert_eq!(
        store.model_limits(MESSAGES, &original).await?,
        limits(None, Some(256))
    );
    let requested = limits(Some(2048), Some(512));
    store
        .set_model_limits(MESSAGES, &original, requested)
        .await?;
    let model = store.model(MESSAGES).await?.unwrap();
    assert_eq!(model.display_name, "Custom");
    assert_eq!(model.anthropic_max_tokens, Some(512));
    assert_eq!(model.max_completion_tokens, None);
    for conflict in [
        "UPDATE model_configs SET max_completion_tokens = 64",
        r#"UPDATE model_configs SET max_completion_tokens = NULL, anthropic_extra_params_enabled = 1,
             anthropic_extra_params_json = '{"max_tokens":64}'"#,
    ] {
        sqlx::query(conflict).execute(store.pool()).await?;
        let current = version(&store, MESSAGES).await?;
        assert!(matches!(
            store.model_limits(MESSAGES, &current).await,
            Err(Error::Config(_))
        ));
        assert!(matches!(
            store.set_model_limits(MESSAGES, &current, requested).await,
            Err(Error::Config(_))
        ));
    }
    store.close().await;
    Ok(())
}
