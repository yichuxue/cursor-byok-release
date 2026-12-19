use super::*;
use crate::{
    model::{ChannelInput, ProviderType},
    store::{models::tests::model_input, now_ms},
};

mod limits;

const ORIGIN: &str = "https://catalog.invalid:8443";

async fn accepts(store: &Store, model: &CatalogModel, recipient: &str) -> bool {
    match store
        .confirmed_model_binding(&model.model_hash, &model.test_version, recipient, false)
        .await
    {
        Ok(_) => true,
        Err(Error::ModelRevoked) => false,
        Err(error) => panic!("unexpected failure: {error}"),
    }
}

#[tokio::test]
async fn catalog_confirmations_survive_reordering_but_not_edits_with_a_stalled_clock() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("targets.db").display());
    let store = Store::connect(&url).await.unwrap();
    let mut input = model_input(None);
    input.base_url = format!("{ORIGIN}/private/chat/completions");
    let legacy = store.create_model(&input).await.unwrap();
    let channel = ChannelInput {
        id: None,
        name: "Local".into(),
        protocol: ProviderType::OpenAiChat,
        base_url: format!("{ORIGIN}/private"),
        use_full_url: false,
        api_key: "unused".into(),
    };
    let selection = [input.model_id.clone()];
    store.save_channel(channel, &selection).await.unwrap();
    let future = now_ms() + 3_600_000;
    for statement in [
        "UPDATE model_configs SET updated_at_ms = ?",
        "UPDATE model_channels SET updated_at_ms = ?",
    ] {
        sqlx::query(statement)
            .bind(future)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let (channels, initial) = store.channel_catalog().await.unwrap();
    assert_eq!(initial.len(), 2);
    let reversed: Vec<_> = initial
        .iter()
        .rev()
        .map(|model| model.model_hash.clone())
        .collect();
    store.reorder_model_catalog(None, &reversed).await.unwrap();
    for model in &initial {
        assert_eq!(model.origin.as_deref(), Some(ORIGIN));
        assert!(!model.test_version.contains("private"));
        assert!(accepts(&store, model, ORIGIN).await);
        assert!(!accepts(&store, model, "https://catalog.invalid").await);
    }

    input.sort_order = store
        .model(&legacy.model_hash)
        .await
        .unwrap()
        .unwrap()
        .sort_order;
    input.api_key.push_str("-changed");
    store
        .update_model(&legacy.model_hash, &input, None)
        .await
        .unwrap();
    let channel = ChannelInput {
        id: Some(channels[0].id.clone()),
        name: channels[0].name.clone(),
        protocol: channels[0].protocol,
        base_url: channels[0].base_url.clone(),
        use_full_url: channels[0].use_full_url,
        api_key: "unused-changed".into(),
    };
    store.save_channel(channel, &selection).await.unwrap();
    let (_, current) = store.channel_catalog().await.unwrap();
    assert_eq!(current.len(), initial.len());
    for (previous, next) in initial.iter().rev().zip(&current) {
        assert_eq!(previous.model_hash, next.model_hash);
        assert_ne!(previous.test_version, next.test_version);
        assert!(!accepts(&store, previous, ORIGIN).await);
        assert!(accepts(&store, next, ORIGIN).await);
    }
    store.close().await;
}
