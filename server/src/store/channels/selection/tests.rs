use crate::{
    app::DesktopGateway,
    model::{ChannelInput, ProviderType},
    store::{ModelPricing, Store},
    Error,
};

fn channel(name: &str) -> ChannelInput {
    ChannelInput {
        id: None,
        name: name.into(),
        protocol: ProviderType::OpenAiChat,
        base_url: format!("https://{name}.invalid/v1"),
        use_full_url: false,
        api_key: "unused".into(),
    }
}

async fn active_ids(store: &Store) -> Vec<String> {
    store
        .model_summaries()
        .await
        .unwrap()
        .into_iter()
        .map(|model| model.model_hash)
        .collect()
}

#[tokio::test]
async fn batch_targets_channel_identities_preserving_default_prices_and_order_across_restart() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open(directory.path(), "test".into(), Default::default())
        .await
        .unwrap();
    let control = gateway.control();
    for name in ["first", "second", "third"] {
        control
            .save_channel(channel(name), &["shared".into()])
            .await
            .unwrap();
    }
    let (channels, models) = control.channel_catalog().await.unwrap();
    let original: Vec<_> = models.into_iter().map(|model| model.model_hash).collect();
    let mut sorted = original.clone();
    sorted.reverse();
    control
        .reorder_model_catalog(&original, &sorted)
        .await
        .unwrap();
    let keep = &sorted[1];
    let batch: Vec<_> = channels
        .into_iter()
        .map(|channel| channel.models[0].id.clone())
        .filter(|id| id != keep)
        .collect();
    control.set_default_model_id(Some(keep)).await.unwrap();
    control
        .set_model_pricing(&batch[0], ModelPricing::Unknown)
        .await
        .unwrap();
    for (ids, expected) in [(&batch[0..1], 1), (&batch[..], 1), (&batch[..], 0)] {
        assert_eq!(
            control
                .set_channel_models_enabled(ids, false)
                .await
                .unwrap(),
            expected
        );
    }
    let (channels, models) = control.channel_catalog().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(&models[0].model_hash, keep);
    assert!(models[0].is_default);
    for model in channels.iter().flat_map(|channel| &channel.models) {
        assert_eq!(model.selected, &model.id == keep);
    }
    gateway.close().await;

    let gateway = DesktopGateway::open(directory.path(), "test".into(), Default::default())
        .await
        .unwrap();
    let control = gateway.control();
    assert_eq!(control.model_summaries().await.unwrap().len(), 1);
    for expected in [2, 0] {
        assert_eq!(
            control
                .set_channel_models_enabled(&batch, true)
                .await
                .unwrap(),
            expected
        );
    }
    let models = control.model_summaries().await.unwrap();
    assert!(models.iter().map(|model| &model.model_hash).eq(&sorted));
    assert!(models[1].is_default);
    assert_eq!(
        control.model_pricing(&batch[0]).await.unwrap(),
        ModelPricing::Unknown
    );
    gateway.close().await;
}

#[tokio::test]
async fn invalid_or_incomplete_batches_preserve_every_selection_and_generation() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("models.db").display());
    let store = Store::connect(&url).await.unwrap();
    store
        .save_channel(channel("test"), &["first".into(), "second".into()])
        .await
        .unwrap();
    let ids = active_ids(&store).await;
    store.set_default_model_id(Some(&ids[1])).await.unwrap();
    for invalid in [
        vec![],
        vec![ids[0].clone(), String::new()],
        vec![ids[0].clone(), "second".into()],
        vec![ids[0].clone(); 2],
    ] {
        assert!(matches!(
            store.set_channel_models_enabled(&invalid, false).await,
            Err(Error::Config(_))
        ));
        assert_eq!(active_ids(&store).await, ids);
    }
    store.set_default_model_id(None).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER skip_second BEFORE UPDATE OF selected ON channel_models
         WHEN OLD.model_id = 'second' BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert!(matches!(
        store.set_channel_models_enabled(&ids, false).await,
        Err(Error::Store(_))
    ));
    assert_eq!(active_ids(&store).await, ids);
    for id in ids {
        assert_eq!(
            store.model_binding(&id).await.unwrap().unwrap().generation,
            0
        );
    }
    assert!(store.default_model_id().await.unwrap().is_none());
    store.close().await;
}

#[tokio::test]
async fn queued_sends_and_old_bindings_cannot_outlive_batch_revocation() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("models.db").display());
    let store = Store::connect(&url).await.unwrap();
    for name in ["first", "second"] {
        store
            .save_channel(channel(name), &["shared".into()])
            .await
            .unwrap();
    }
    let ids = active_ids(&store).await;
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(ids[0].as_str())
    );
    let sending = store.authorize_send(&ids[0], 0).await.unwrap();
    let disable = store.set_channel_models_enabled(&ids, false);
    tokio::pin!(disable);
    assert!(futures_util::poll!(&mut disable).is_pending());
    let queued = store.authorize_send(&ids[1], 0);
    tokio::pin!(queued);
    assert!(futures_util::poll!(&mut queued).is_pending());
    drop(sending);
    assert_eq!(disable.await.unwrap(), 2);
    assert!(matches!(queued.await, Err(Error::ModelRevoked)));
    assert!(store.default_model_id().await.unwrap().is_none());
    assert_eq!(
        store.set_channel_models_enabled(&ids, false).await.unwrap(),
        0
    );
    assert_eq!(
        store.set_channel_models_enabled(&ids, true).await.unwrap(),
        2
    );
    for id in &ids {
        assert!(matches!(
            store.authorize_send(id, 0).await,
            Err(Error::ModelRevoked)
        ));
        let binding = store.model_binding(id).await.unwrap().unwrap();
        assert_eq!(binding.generation, 1);
        drop(store.authorize_send(id, binding.generation).await.unwrap());
    }
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(ids[0].as_str())
    );
    store.close().await;
}

fn channel_with_protocol(name: &str, protocol: ProviderType) -> ChannelInput {
    ChannelInput {
        id: None,
        name: name.into(),
        protocol,
        base_url: format!("https://{name}.invalid/v1"),
        use_full_url: false,
        api_key: "unused".into(),
    }
}

#[tokio::test]
async fn reconcile_default_prioritizes_enabled_grants_and_agent_models_over_gemini() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("priority.db").display()
    );
    let store = Store::connect(&url).await.unwrap();

    // Empty store reconciliation should not write a redundant default_model row.
    store.reconcile_default_model().await.unwrap();
    let row_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM service_settings WHERE setting_key = 'default_model'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(row_count, 0);

    // 1. Sole Gemini model becomes fallback default.
    store
        .save_channel(
            channel_with_protocol("gemini-only", ProviderType::Gemini),
            &["gemini-2.5".into()],
        )
        .await
        .unwrap();
    let gemini_id = active_ids(&store).await.remove(0);
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(gemini_id.as_str())
    );

    // 2. Adding a granted agent channel replaces the Gemini default automatically.
    store
        .save_channel(
            channel_with_protocol("agent-granted", ProviderType::OpenAiChat),
            &["gpt-agent".into()],
        )
        .await
        .unwrap();
    let models = store.model_summaries().await.unwrap();
    let agent_id = models
        .iter()
        .find(|m| m.model_id == "gpt-agent")
        .unwrap()
        .model_hash
        .clone();
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(agent_id.as_str())
    );

    // 3. Even when Gemini has lower sort_order, reconciling from cleared/ungranted state picks
    //    the granted agent model over Gemini.
    store.set_default_model_id(Some(&gemini_id)).await.unwrap();
    store.reconcile_default_model().await.unwrap();
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(agent_id.as_str())
    );

    // 4. Revoking the agent channel's grant makes it ungranted; reconciling replaces it with
    //    the granted Gemini model (enabled-grant priority beats ungranted agent).
    let (channels, _) = store.channel_catalog().await.unwrap();
    let agent_channel_id = channels
        .iter()
        .find(|c| c.name == "agent-granted")
        .unwrap()
        .id
        .clone();
    sqlx::query("UPDATE channel_grants SET status = 'revoked' WHERE channel_id = ?")
        .bind(&agent_channel_id)
        .execute(store.pool())
        .await
        .unwrap();
    store.reconcile_default_model().await.unwrap();
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(gemini_id.as_str())
    );

    // 5. Adding a new granted agent channel replaces the ungranted/Gemini default.
    store.set_default_model_id(Some(&agent_id)).await.unwrap();
    store
        .save_channel(
            channel_with_protocol("anthropic-granted", ProviderType::Anthropic),
            &["claude-agent".into()],
        )
        .await
        .unwrap();
    let claude_id = store
        .model_summaries()
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.model_id == "claude-agent")
        .unwrap()
        .model_hash;
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(claude_id.as_str())
    );

    // 6. Calling reconcile_default_model when all models are disabled does not rewrite 'null'.
    let all_ids = active_ids(&store).await;
    store
        .set_channel_models_enabled(&all_ids, false)
        .await
        .unwrap();
    assert_eq!(store.default_model_id().await.unwrap(), None);
    let updated_before: i64 = sqlx::query_scalar(
        "SELECT updated_at_ms FROM service_settings WHERE setting_key = 'default_model'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    store.reconcile_default_model().await.unwrap();
    let updated_after: i64 = sqlx::query_scalar(
        "SELECT updated_at_ms FROM service_settings WHERE setting_key = 'default_model'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(updated_before, updated_after);

    store.close().await;
}

#[tokio::test]
async fn delete_model_transfers_default_to_remaining_model_and_clears_when_empty() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open(directory.path(), "test".into(), Default::default())
        .await
        .unwrap();
    let control = gateway.control();

    control
        .save_channel(
            channel_with_protocol("gemini-ch", ProviderType::Gemini),
            &["gemini-text".into()],
        )
        .await
        .unwrap();
    control
        .save_channel(
            channel_with_protocol("openai-ch", ProviderType::OpenAiChat),
            &["gpt-first".into(), "gpt-second".into()],
        )
        .await
        .unwrap();

    let (channels, models) = control.channel_catalog().await.unwrap();
    let openai_ch = channels.iter().find(|c| c.name == "openai-ch").unwrap();
    let gemini_ch = channels.iter().find(|c| c.name == "gemini-ch").unwrap();
    let first = models.iter().find(|m| m.model_id == "gpt-first").unwrap();
    let second = models.iter().find(|m| m.model_id == "gpt-second").unwrap();
    let gemini = models.iter().find(|m| m.model_id == "gemini-text").unwrap();
    assert_eq!(
        control.default_model_id().await.unwrap().as_deref(),
        Some(first.model_hash.as_str())
    );

    // Deleting the default agent model transfers default to the remaining agent model (not Gemini).
    control
        .delete_model(&first.model_hash, Some(&openai_ch.revision))
        .await
        .unwrap();
    assert_eq!(
        control.default_model_id().await.unwrap().as_deref(),
        Some(second.model_hash.as_str())
    );

    // Deleting the last agent model falls back to the remaining Gemini model.
    let (channels, _) = control.channel_catalog().await.unwrap();
    let openai_rev = channels
        .iter()
        .find(|c| c.name == "openai-ch")
        .unwrap()
        .revision
        .clone();
    control
        .delete_model(&second.model_hash, Some(&openai_rev))
        .await
        .unwrap();
    assert_eq!(
        control.default_model_id().await.unwrap().as_deref(),
        Some(gemini.model_hash.as_str())
    );

    // Deleting the final model clears default_model to None.
    control
        .delete_model(&gemini.model_hash, Some(&gemini_ch.revision))
        .await
        .unwrap();
    assert_eq!(control.default_model_id().await.unwrap(), None);

    // Startup reconciliation API is callable via ControlService too.
    control.reconcile_default_model().await.unwrap();
    assert_eq!(control.default_model_id().await.unwrap(), None);

    gateway.close().await;
}
