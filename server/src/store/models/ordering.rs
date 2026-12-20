use super::{tests::model_input, Store};
use crate::model::{ChannelInput, ProviderType};

fn channel(id: Option<String>) -> ChannelInput {
    ChannelInput {
        id,
        name: "Test channel".into(),
        protocol: ProviderType::OpenAiChat,
        base_url: "https://test.invalid/v1".into(),
        use_full_url: false,
        api_key: "unused".into(),
    }
}

async fn ids(store: &Store) -> Vec<String> {
    store
        .model_summaries()
        .await
        .unwrap()
        .into_iter()
        .map(|model| model.model_hash)
        .collect()
}

#[tokio::test]
async fn active_order_keeps_disabled_slots_and_new_models_append_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("catalog.db").display());
    let store = Store::connect(&url).await.unwrap();
    let original = ["first".into(), "middle".into(), "third".into()];
    store.save_channel(channel(None), &original).await.unwrap();
    let (channels, _) = store.channel_catalog().await.unwrap();
    let edit = || channel(Some(channels[0].id.clone()));
    let initial = ids(&store).await;
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(initial[0].as_str())
    );
    store
        .save_channel(edit(), &[original[0].clone(), original[2].clone()])
        .await
        .unwrap();
    assert!(store.set_default_model_id(Some(&initial[1])).await.is_err());
    assert!(store
        .reorder_model_catalog(Some(&initial), &initial)
        .await
        .is_err());
    let previous = ids(&store).await;
    let reordered = [initial[2].clone(), initial[0].clone()];
    store
        .reorder_model_catalog(Some(&previous), &reordered)
        .await
        .unwrap();
    assert_eq!(ids(&store).await, reordered);
    store.save_channel(edit(), &original).await.unwrap();
    store
        .save_channel(channel(None), &["aaa".into()])
        .await
        .unwrap();
    store.close().await;
    let store = Store::connect(&url).await.unwrap();
    let models = store.model_summaries().await.unwrap();
    assert_eq!(models.len(), 4);
    assert_eq!(models[0].model_hash, initial[2]);
    assert_eq!(models[1].model_hash, initial[1]);
    assert_eq!(models[2].model_hash, initial[0]);
    assert!(models[2].is_default);
    assert_eq!(models[3].model_id, "aaa");
    store.close().await;
}

#[tokio::test]
async fn only_one_concurrent_reorder_can_consume_a_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("catalog.db").display());
    let store = Store::connect(&url).await.unwrap();
    store
        .save_channel(channel(None), &["one".into(), "two".into(), "three".into()])
        .await
        .unwrap();
    let initial = ids(&store).await;
    let mut left = initial.clone();
    left.swap(0, 1);
    let mut right = initial.clone();
    right.swap(1, 2);
    let (first, second) = tokio::join!(
        store.reorder_model_catalog(Some(&initial), &left),
        store.reorder_model_catalog(Some(&initial), &right)
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let saved = if first.is_ok() { left } else { right };
    assert_eq!(ids(&store).await, saved);
    for invalid in [
        saved[..2].to_vec(),
        vec![saved[0].clone(); 3],
        vec![saved[1].clone(), saved[0].clone(), "unknown".into()],
    ] {
        assert!(store
            .reorder_model_catalog(Some(&saved), &invalid)
            .await
            .is_err());
        assert!(store.reorder_models(&invalid).await.is_err());
        assert_eq!(ids(&store).await, saved);
    }
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(initial[0].as_str())
    );
    store.close().await;
}

#[tokio::test]
async fn mixed_catalog_rolls_back_after_the_second_write_fails() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("catalog.db").display());
    let store = Store::connect(&url).await.unwrap();
    let standalone = store
        .create_model(&crate::model::ModelConfigInput {
            sort_order: 7,
            ..model_input(None)
        })
        .await
        .unwrap();
    store
        .save_channel(channel(None), &["model".into()])
        .await
        .unwrap();
    let before = ids(&store).await;
    let mut after = before.clone();
    after.reverse();
    sqlx::query(
        "CREATE TRIGGER reject_sort BEFORE UPDATE OF sort_order ON model_configs
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert!(store
        .reorder_model_catalog(Some(&before), &after)
        .await
        .is_err());
    assert_eq!(ids(&store).await, before);
    let position: i64 = sqlx::query_scalar("SELECT sort_order FROM channel_models")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(position, 8);
    sqlx::query("DROP TRIGGER reject_sort")
        .execute(store.pool())
        .await
        .unwrap();
    let saved = store.reorder_models(&after).await.unwrap();
    assert_eq!(saved[1].model_hash, standalone.model_hash);
    assert_eq!(saved[1].sort_order, 2);
    assert_eq!(ids(&store).await, after);
    store.close().await;
}
