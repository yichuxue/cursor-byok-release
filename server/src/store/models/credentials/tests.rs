use super::{
    binding, channel, draft, inherited, snapshot, with_channel, ModelConfig, ProviderType, Store,
};
use crate::Result;

async fn reject_writes(store: &Store, source: &ModelConfig, revision: Option<&str>) -> Result<()> {
    let id = &source.model_hash;
    let channel = snapshot(store, source).await;
    let before = binding(store, id).await;
    let count = store.model_summaries().await?.len();
    let changes = store.call_changes.subscribe();
    let mut metadata = inherited("source");
    metadata.display_name = format!("{} edited", before.config.display_name);
    assert!(store.update_model(id, &metadata, revision).await.is_err());
    let mut replacement = draft("source");
    replacement.api_key.push_str("-replacement");
    assert!(store
        .update_model(id, &replacement, revision)
        .await
        .is_err());
    assert!(store
        .create_models_from(id, &[inherited("new")], revision)
        .await
        .is_err());
    assert!(store.delete_model(id, revision).await.is_err());
    assert!(!changes.has_changed().unwrap());
    assert_eq!(snapshot(store, source).await.revision, channel.revision);
    assert_eq!(store.model_summaries().await?.len(), count);
    let after = binding(store, id).await;
    assert_eq!(after.config.display_name, before.config.display_name);
    assert_eq!(after.config.updated_at_ms, before.config.updated_at_ms);
    assert!(after.config.credential_ref == before.config.credential_ref);
    Ok(())
}

#[tokio::test]
async fn model_writes_require_the_opened_channels_own_revision() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (store, source) = with_channel(&directory).await;
    let opened = snapshot(&store, &source).await;
    store
        .save_channel_draft(
            channel(None),
            &["source".into()],
            "",
            &std::collections::BTreeMap::new(),
        )
        .await?;
    let peer = store
        .channel_catalog()
        .await?
        .0
        .into_iter()
        .find(|channel| channel.id != opened.id)
        .unwrap();
    assert_ne!(peer.revision, opened.revision);
    for revision in [
        None,
        Some(""),
        Some("invalid"),
        Some(peer.revision.as_str()),
    ] {
        reject_writes(&store, &source, revision).await?;
    }
    let mut metadata = inherited("source");
    metadata.display_name = "Edited".into();
    let updated = store
        .update_model(&source.model_hash, &metadata, Some(&opened.revision))
        .await?;
    assert_eq!(updated.display_name, metadata.display_name);
    let current = snapshot(&store, &source).await;
    assert_ne!(current.revision, opened.revision);
    reject_writes(&store, &source, Some(&opened.revision)).await?;
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn sibling_selection_expires_all_edits_even_after_restoring_the_selection() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (store, source) = with_channel(&directory).await;
    let id = &source.model_hash;
    let initial = snapshot(&store, &source).await;
    let sibling = store
        .create_models_from(id, &[inherited("sibling")], Some(&initial.revision))
        .await?
        .pop()
        .unwrap();
    let opened = snapshot(&store, &source).await;
    assert_ne!(opened.revision, initial.revision);
    let before = binding(&store, id).await;
    let ids = std::slice::from_ref(&sibling.model_hash);
    for enabled in [false, true] {
        assert_eq!(store.set_channel_models_enabled(ids, enabled).await?, 1);
        let current = snapshot(&store, &source).await;
        assert_ne!(current.revision, opened.revision);
        let active = binding(&store, id).await;
        assert_eq!(active.generation, before.generation);
        assert_eq!(active.config.updated_at_ms, before.config.updated_at_ms);
        assert!(store.model_api_key(&active).await.is_ok());
        reject_writes(&store, &source, Some(&opened.revision)).await?;
    }
    let restored = snapshot(&store, &source).await;
    let mut metadata = inherited("source");
    metadata.display_name = "Edited".into();
    store
        .update_model(id, &metadata, Some(&restored.revision))
        .await?;
    let edited = snapshot(&store, &source).await;
    store
        .create_models_from(id, &[inherited("new")], Some(&edited.revision))
        .await?;
    let added = snapshot(&store, &source).await;
    store.delete_model(id, Some(&added.revision)).await?;
    assert!(store.model_binding(id).await?.is_none());
    assert_eq!(snapshot(&store, &source).await.models.len(), 2);
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn channel_inheritance_rolls_back_every_member_on_conflict_or_group_change() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (store, source) = with_channel(&directory).await;
    let id = &source.model_hash;
    let opened = snapshot(&store, &source).await;
    let mut duplicate = inherited("source");
    duplicate.display_name = "Copy".into();
    let mut repeated = inherited("member");
    repeated.display_name = "Another copy".into();
    let mut separate = inherited("separate");
    separate.group_name = Some("Independent".into());
    for invalid in [duplicate, repeated, separate] {
        assert!(store
            .create_models_from(id, &[inherited("member"), invalid], Some(&opened.revision))
            .await
            .is_err());
        let (channels, models) = store.channel_catalog().await?;
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].revision, opened.revision);
        assert_eq!(channels[0].models.len(), 1);
        assert_eq!(models.len(), 1);
        assert_eq!(&models[0].model_hash, id);
    }
    let members = store
        .create_models_from(
            id,
            &[inherited("member"), inherited("another")],
            Some(&opened.revision),
        )
        .await?;
    assert_eq!(members.len(), 2);
    assert!(members
        .iter()
        .all(|member| member.channel_id == source.channel_id));
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn splitting_a_shared_channel_requires_an_explicit_replacement() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (store, source) = with_channel(&directory).await;
    let id = &source.model_hash;
    let opened = snapshot(&store, &source).await;
    let sibling = store
        .create_models_from(id, &[inherited("member")], Some(&opened.revision))
        .await?
        .pop()
        .unwrap();
    let ids = std::slice::from_ref(&sibling.model_hash);
    let mut separate = inherited("source");
    separate.group_name = Some("Separate".into());
    for enabled in [true, false] {
        store.set_channel_models_enabled(ids, enabled).await?;
        let before = binding(&store, id).await;
        let current = snapshot(&store, &source).await;
        assert!(store
            .update_model(id, &separate, Some(&current.revision))
            .await
            .is_err());
        let unchanged = binding(&store, id).await;
        assert_eq!(unchanged.config.channel_id, source.channel_id);
        assert_eq!(unchanged.config.updated_at_ms, before.config.updated_at_ms);
    }
    separate.api_key = "split-fixture".into();
    let current = snapshot(&store, &source).await;
    let moved = store
        .update_model(id, &separate, Some(&current.revision))
        .await?;
    assert!(moved.channel_id.is_some());
    assert_ne!(moved.channel_id, source.channel_id);
    assert!(moved.credential_ref != source.credential_ref);
    let current = binding(&store, id).await;
    assert!(store.model_api_key(&current).await? == separate.api_key);
    store.set_channel_models_enabled(ids, true).await?;
    let original = binding(&store, &sibling.model_hash).await;
    assert_eq!(original.config.channel_id, source.channel_id);
    assert!(store.model_api_key(&original).await? == draft("source").api_key);
    store.close().await;
    Ok(())
}

#[tokio::test]
async fn saved_headers_survive_rotation_but_never_cross_destinations() -> Result<()> {
    for change in ["address", "protocol", "mode"] {
        let directory = tempfile::tempdir()?;
        let (store, source) = with_channel(&directory).await;
        let id = &source.model_hash;
        let models = std::slice::from_ref(&source.model_id);
        let mut metadata = inherited("source");
        metadata.custom_headers_enabled = true;
        metadata.custom_headers = serde_json::json!({"x-fixture-project": "original"});
        let opened = snapshot(&store, &source).await;
        store
            .update_model(id, &metadata, Some(&opened.revision))
            .await?;
        let mut rotated = channel(source.channel_id.clone());
        rotated.api_key.push_str("-rotated");
        let edited = snapshot(&store, &source).await;
        let empty = std::collections::BTreeMap::new();
        store
            .save_channel_draft(rotated, models, &edited.revision, &empty)
            .await?;
        let original = binding(&store, id).await;
        assert!(original.config.custom_headers_enabled);
        assert!(original.config.custom_headers == metadata.custom_headers);

        let mut next = channel(source.channel_id.clone());
        next.api_key.push_str("-next");
        match change {
            "address" => next.base_url = "https://other.invalid/service".into(),
            "protocol" => next.protocol = ProviderType::OpenAiResponses,
            _ => next.use_full_url = true,
        }
        let current = snapshot(&store, &source).await;
        store
            .save_channel_draft(next, models, &current.revision, &empty)
            .await?;
        let changed = binding(&store, id).await;
        assert!(!changed.config.custom_headers_enabled, "{change}");
        assert!(
            changed.config.custom_headers == serde_json::json!({}),
            "{change}"
        );
        assert!(changed.config.credential_ref != original.config.credential_ref);
        let destination = snapshot(&store, &source).await;
        store
            .save_channel_draft(
                channel(source.channel_id.clone()),
                models,
                &destination.revision,
                &empty,
            )
            .await?;
        let restored = binding(&store, id).await;
        assert!(!restored.config.custom_headers_enabled, "{change}");
        store.close().await;
    }
    Ok(())
}
