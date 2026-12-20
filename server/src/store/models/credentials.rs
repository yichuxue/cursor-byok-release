use super::{tests::model_input, ModelBinding, ModelConfigInput, ModelType, Store};
use crate::{
    model::{ChannelInput, ChannelSummary, ModelConfig, ProviderType},
    store::Credentials,
    Error,
};

mod tests;

fn database(directory: &tempfile::TempDir) -> String {
    format!("sqlite://{}", directory.path().join("models.db").display())
}

fn draft(name: &str) -> ModelConfigInput {
    ModelConfigInput {
        model_id: name.into(),
        display_name: name.into(),
        base_url: "https://models.invalid/service".into(),
        use_full_url: false,
        api_key: "model-fixture-value".into(),
        ..model_input(Some("Shared"))
    }
}

fn inherited(name: &str) -> ModelConfigInput {
    ModelConfigInput {
        api_key: String::new(),
        ..draft(name)
    }
}

fn channel(id: Option<String>) -> ChannelInput {
    let source = draft("source");
    ChannelInput {
        id,
        name: source.group_name.unwrap(),
        protocol: ProviderType::OpenAiChat,
        base_url: source.base_url,
        use_full_url: source.use_full_url,
        api_key: source.api_key,
    }
}

async fn with_channel(directory: &tempfile::TempDir) -> (Store, ModelConfig) {
    let store = Store::connect(&database(directory)).await.unwrap();
    store
        .save_channel_draft(
            channel(None),
            &["source".into()],
            "",
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    let source = store.models().await.unwrap().pop().unwrap();
    (store, source)
}

async fn snapshot(store: &Store, source: &ModelConfig) -> ChannelSummary {
    let id = source.channel_id.as_deref().unwrap();
    store
        .channel_catalog()
        .await
        .unwrap()
        .0
        .into_iter()
        .find(|channel| channel.id == id)
        .unwrap()
}

async fn binding(store: &Store, id: &str) -> ModelBinding {
    store.model_binding(id).await.unwrap().unwrap()
}

#[tokio::test]
async fn only_an_explicit_source_shares_references_and_rotation_preserves_bound_calls() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&database(&directory)).await.unwrap();
    let original = draft("first");
    let models = store
        .create_models(&[original.clone(), draft("second")])
        .await
        .unwrap();
    assert_eq!(models.len(), 2);
    let first = &models[0];
    assert!(first.credential_ref != models[1].credential_ref);
    assert!(models.iter().all(|model| model.channel_id.is_none()));
    let id = &first.model_hash;
    let bound = binding(&store, id).await;
    let copies = store
        .create_models_from(id, &[inherited("third"), inherited("fourth")], None)
        .await
        .unwrap();
    assert_eq!(copies.len(), 2);
    assert_ne!(copies[0].model_hash, copies[1].model_hash);
    for copy in &copies {
        assert!(copy.channel_id.is_none());
        assert!(copy.credential_ref == first.credential_ref);
    }

    let renamed = store
        .update_model(id, &inherited("renamed"), None)
        .await
        .unwrap();
    assert!(renamed.credential_ref == first.credential_ref);
    let mut replacement = draft("renamed");
    replacement.api_key.push_str("-rotated");
    let rotated = store.update_model(id, &replacement, None).await.unwrap();
    assert_eq!(&rotated.model_hash, id);
    assert!(rotated.credential_ref != first.credential_ref);
    let latest = binding(&store, id).await;
    assert_eq!(latest.generation, bound.generation);
    assert!(store.authorize_send(id, bound.generation).await.is_ok());
    assert!(store.model_api_key(&bound).await.unwrap() == original.api_key);
    assert!(store.model_api_key(&latest).await.unwrap() == replacement.api_key);
    for copy in copies {
        let copied = binding(&store, &copy.model_hash).await;
        assert!(copied.config.credential_ref == first.credential_ref);
        assert!(store.model_api_key(&copied).await.unwrap() == original.api_key);
    }
    assert!(matches!(
        store
            .insert_models(&[inherited("stale")], Some(&bound), None)
            .await,
        Err(Error::ModelRevoked)
    ));
    assert_eq!(store.models().await.unwrap().len(), 4);
    store.close().await;
}

#[tokio::test]
async fn channel_inheritance_preserves_membership_and_per_model_revocation() {
    let directory = tempfile::tempdir().unwrap();
    let (store, source) = with_channel(&directory).await;
    let opened = snapshot(&store, &source).await;
    let member = store
        .create_models_from(
            &source.model_hash,
            &[inherited("member")],
            Some(&opened.revision),
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    let mut separate = draft("separate");
    separate.group_name = Some("Independent".into());
    separate.api_key.push_str("-independent");
    let independent = store.create_model(&separate).await.unwrap();
    assert!(source.channel_id.is_some());
    assert_eq!(member.channel_id, source.channel_id);
    assert!(independent.channel_id.is_none());
    assert!(independent.credential_ref != source.credential_ref);
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM model_configs WHERE credential_ref = ?")
            .bind(&source.credential_ref)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(rows, 1);
    let (channels, catalog) = store.channel_catalog().await.unwrap();
    assert_eq!(catalog.len(), 3);
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].models.len(), 2);
    let member_id = &member.model_hash;
    let bound = binding(&store, member_id).await;
    assert!(bound.config.credential_ref == source.credential_ref);
    let ids = std::slice::from_ref(member_id);
    store.set_channel_models_enabled(ids, false).await.unwrap();
    let disabled = snapshot(&store, &source).await;
    assert!(store.model_binding(member_id).await.unwrap().is_none());
    assert!(matches!(
        store
            .create_models_from(member_id, &[inherited("blocked")], Some(&disabled.revision))
            .await,
        Err(Error::ModelRevoked)
    ));
    store.set_channel_models_enabled(ids, true).await.unwrap();
    let enabled = snapshot(&store, &source).await;
    let mut locked = store.clone();
    locked.credentials = store.credentials.as_unavailable();
    assert!(matches!(
        locked.model_api_key(&bound).await,
        Err(Error::ModelRevoked)
    ));
    assert!(matches!(
        store.authorize_send(member_id, bound.generation).await,
        Err(Error::ModelRevoked)
    ));
    assert!(matches!(
        store
            .insert_models(&[inherited("stale")], Some(&bound), Some(&enabled.revision),)
            .await,
        Err(Error::ModelRevoked)
    ));
    let active = binding(&store, member_id).await;
    assert!(active.config.credential_ref == source.credential_ref);
    assert!(store
        .authorize_send(member_id, active.generation)
        .await
        .is_ok());
    for (unaffected, expected) in [
        (&source, draft("source").api_key),
        (&independent, separate.api_key),
    ] {
        let sibling = binding(&store, &unaffected.model_hash).await;
        assert!(sibling.config.credential_ref == unaffected.credential_ref);
        assert!(store.model_api_key(&sibling).await.unwrap() == expected);
        assert!(store
            .authorize_send(&unaffected.model_hash, 0)
            .await
            .is_ok());
    }
    assert_eq!(store.models().await.unwrap().len(), 3);
    let channel_id = source.channel_id.as_deref().unwrap();
    let mut rotated = channel(Some(channel_id.to_owned()));
    rotated.api_key = "rotated-channel-key".into();
    let current_snapshot = snapshot(&store, &source).await;
    store
        .save_channel_draft(
            rotated,
            &["source".into(), "member".into()],
            &current_snapshot.revision,
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    for affected in [&source, &member] {
        let current = binding(&store, &affected.model_hash).await;
        assert_eq!(
            store.model_api_key(&current).await.unwrap(),
            "rotated-channel-key"
        );
    }
    sqlx::query("UPDATE channel_grants SET status = 'revoked' WHERE channel_id = ?")
        .bind(channel_id)
        .execute(store.pool())
        .await
        .unwrap();
    for affected in [&source, &member] {
        let current = binding(&store, &affected.model_hash).await;
        assert!(store.model_api_key(&current).await.is_err());
    }
    let unaffected = binding(&store, &independent.model_hash).await;
    assert!(store.model_api_key(&unaffected).await.is_ok());
    store.close().await;
}

#[tokio::test]
async fn inheritance_and_blank_edits_require_the_same_address_protocol_and_url_mode() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&database(&directory)).await.unwrap();
    let original = draft("source");
    let source = store.create_model(&original).await.unwrap();
    let id = &source.model_hash;
    let mut moved = inherited("moved");
    moved.base_url = "https://models.invalid/another-service".into();
    let mut changed = inherited("changed");
    changed.model_type = ModelType::Anthropic;
    let mut protocol = inherited("protocol");
    protocol.openai_endpoint = crate::model::OPENAI_RESPONSES_ENDPOINT.into();
    let mut mode = inherited("mode");
    mode.use_full_url = true;
    for invalid in [&moved, &changed, &protocol, &mode] {
        assert!(matches!(
            store
                .create_models_from(id, &[inherited("valid"), invalid.clone()], None)
                .await,
            Err(Error::Config(_))
        ));
        assert!(matches!(
            store.update_model(id, invalid, None).await,
            Err(Error::Config(_))
        ));
    }
    assert!(matches!(
        store
            .create_models_from(id, &[draft("ambiguous")], None)
            .await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        store.create_model(&inherited("no-source")).await,
        Err(Error::Config(_))
    ));
    let current = store.model(id).await.unwrap().unwrap();
    assert_eq!(current.updated_at_ms, source.updated_at_ms);
    assert!(current.credential_ref == source.credential_ref);
    assert_eq!(store.models().await.unwrap().len(), 1);
    moved.api_key = original.api_key.clone();
    let updated = store.update_model(id, &moved, None).await.unwrap();
    assert!(updated.credential_ref != source.credential_ref);
    changed.base_url = moved.base_url;
    changed.api_key = original.api_key;
    let updated_type = store.update_model(id, &changed, None).await.unwrap();
    assert!(updated_type.credential_ref != updated.credential_ref);
    store.close().await;
}

#[tokio::test]
async fn an_unavailable_credential_keeps_catalogs_readable_and_never_overwrites_the_binding() {
    let directory = tempfile::tempdir().unwrap();
    let url = database(&directory);
    let store = Store::connect(&url).await.unwrap();
    let original = draft("source");
    let source = store.create_model(&original).await.unwrap();
    let id = &source.model_hash;
    store.close().await;

    let store = Store::connect_with_credentials(&url, Credentials::unavailable())
        .await
        .unwrap();
    let bound = binding(&store, id).await;
    assert!(matches!(
        store.model_api_key(&bound).await,
        Err(Error::CredentialsUnavailable)
    ));
    assert!(matches!(
        store
            .create_models_from(id, &[inherited("blocked")], None)
            .await,
        Err(Error::CredentialsUnavailable)
    ));
    for attempted in [inherited("retained"), draft("replacement")] {
        assert!(matches!(
            store.update_model(id, &attempted, None).await,
            Err(Error::CredentialsUnavailable)
        ));
    }
    let (_, catalog) = store.channel_catalog().await.unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(&catalog[0].model_hash, id);
    let serialized = serde_json::to_string(&store.models().await.unwrap()).unwrap();
    for output in [serialized, format!("{catalog:?}")] {
        assert!(!output.contains("credential_ref"));
        assert!(!output.contains(&source.credential_ref));
        assert!(!output.contains(&original.api_key));
    }
    store.close().await;
    let store = Store::connect(&url).await.unwrap();
    let unchanged = binding(&store, id).await;
    assert_eq!(unchanged.config.updated_at_ms, source.updated_at_ms);
    assert_eq!(unchanged.config.model_id, original.model_id);
    assert!(unchanged.config.credential_ref == source.credential_ref);
    assert!(store.model_api_key(&unchanged).await.unwrap() == original.api_key);
    store.close().await;
}

#[tokio::test]
async fn failed_model_writes_delete_newly_created_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("cleanup-models.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    let saved = store.create_model(&draft("first")).await.unwrap();
    let baseline = store.credentials.count().await;

    sqlx::raw_sql(
        "CREATE TRIGGER reject_model_insert BEFORE INSERT ON model_configs BEGIN
            SELECT RAISE(ABORT, 'simulated insert failure');
         END;
         CREATE TRIGGER reject_model_update BEFORE UPDATE ON model_configs BEGIN
            SELECT RAISE(ABORT, 'simulated update failure');
         END;",
    )
    .execute(store.pool())
    .await
    .unwrap();

    assert!(store.create_model(&draft("second")).await.is_err());
    assert_eq!(store.credentials.count().await, baseline);

    let mut updated = draft("first");
    updated.api_key = "replacement-secret".into();
    assert!(store
        .update_model(&saved.model_hash, &updated, None)
        .await
        .is_err());
    assert_eq!(store.credentials.count().await, baseline);

    store.close().await;
}
