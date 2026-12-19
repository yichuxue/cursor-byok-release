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
        ids.clone(),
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
    assert!(store.default_model_id().await.unwrap().is_none());
    store.close().await;
}
