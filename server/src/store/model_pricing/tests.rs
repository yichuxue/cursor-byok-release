use super::*;
use crate::{
    model::{ChannelInput, NewLlmCall, ProviderType, SendState, Usage},
    store::LlmCallMetrics,
};

const RATES: TokenPricingSettings = TokenPricingSettings {
    input_per_million: 2.0,
    output_per_million: 4.0,
    cache_read_per_million: 1.0,
    cache_write_per_million: 3.0,
};

const FREE: TokenPricingSettings = TokenPricingSettings {
    input_per_million: 0.0,
    output_per_million: 0.0,
    cache_read_per_million: 0.0,
    cache_write_per_million: 0.0,
};

fn channel(name: &str, id: Option<String>) -> ChannelInput {
    ChannelInput {
        id,
        name: name.into(),
        protocol: ProviderType::OpenAiChat,
        base_url: format!("https://{name}.invalid/v1"),
        use_full_url: false,
        api_key: "unused".into(),
    }
}

async fn add_channel(store: &Store, name: &str) -> (String, String) {
    store
        .save_channel(channel(name, None), &["shared".into()])
        .await
        .unwrap();
    let (channels, _) = store.channel_catalog().await.unwrap();
    let saved = channels.iter().find(|entry| entry.name == name).unwrap();
    (saved.id.clone(), saved.models[0].id.clone())
}

fn call(id: &str, model_hash: &str) -> NewLlmCall {
    NewLlmCall {
        call_id: id.into(),
        run_id: id.into(),
        conversation_id: id.into(),
        provider_call_index: 0,
        selection_reason: None,
        model_hash: model_hash.into(),
        provider_type: ProviderType::OpenAiChat,
        provider_url: String::new(),
        request_type: ProviderType::OpenAiChat,
        request_url: String::new(),
        model_id: "shared".into(),
        display_name: "shared".into(),
        reasoning_effort: None,
        fast: false,
        context_window_tokens: None,
        message_count: 1,
        tool_count: 0,
        detailed: false,
    }
}

#[tokio::test]
async fn registration_fixes_the_channel_price_for_later_attempts_and_usage() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("calls.db").display());
    let store = Store::connect(&url).await.unwrap();
    let (_, first) = add_channel(&store, "first").await;
    let (second_channel, second) = add_channel(&store, "second").await;
    let changed = TokenPricingSettings {
        input_per_million: 8.0,
        ..RATES
    };
    let global = TokenPricingSettings {
        output_per_million: 10.0,
        ..RATES
    };
    store.set_pricing_settings(global).await.unwrap();
    store
        .set_model_pricing(&second, ModelPricing::Unknown)
        .await
        .unwrap();
    for (id, pricing) in [
        ("original", ModelPricing::Custom(RATES)),
        ("changed", ModelPricing::Custom(changed)),
        ("free", ModelPricing::Custom(FREE)),
        ("inherited", ModelPricing::Inherit),
    ] {
        store.set_model_pricing(&first, pricing).await.unwrap();
        assert_eq!(store.model_pricing(&first).await.unwrap(), pricing);
        store.start_llm_call(&call(id, &first)).await.unwrap();
    }
    store
        .start_llm_call(&call("unknown", &second))
        .await
        .unwrap();
    let order = [first.clone(), second.clone()];
    let reversed = [second.clone(), first.clone()];
    store
        .reorder_model_catalog(Some(&order), &reversed)
        .await
        .unwrap();
    assert_eq!(
        store.model_pricing(&first).await.unwrap(),
        ModelPricing::Inherit
    );
    assert_eq!(
        store.model_pricing(&second).await.unwrap(),
        ModelPricing::Unknown
    );
    store
        .set_pricing_settings(Default::default())
        .await
        .unwrap();
    store
        .set_model_pricing(&second, ModelPricing::Custom(RATES))
        .await
        .unwrap();

    let expected = [
        ("original", Some(11.25), Some(RATES)),
        ("changed", Some(17.25), Some(changed)),
        ("free", Some(0.0), Some(FREE)),
        ("inherited", Some(23.25), Some(global)),
        ("unknown", None, None),
    ];
    for (id, _, _) in expected {
        store
            .start_llm_attempt(
                id,
                None,
                &LlmCallMetrics {
                    send_state: SendState::SendStarted,
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        store
            .record_llm_call_metrics(
                id,
                &LlmCallMetrics {
                    send_state: SendState::ResponseReceived,
                    response_model_id: Some("reported".into()),
                    usage: Some(Usage {
                        input_tokens: Some(1_750_000),
                        output_tokens: Some(2_000_000),
                        cache_read_tokens: Some(500_000),
                        cache_write_tokens: Some(250_000),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .finish_llm_call(id, "completed", None, 1, None, None)
            .await
            .unwrap();
    }
    let channel = store
        .channel_catalog()
        .await
        .unwrap()
        .0
        .into_iter()
        .find(|channel| channel.id == second_channel)
        .unwrap();
    store
        .delete_model(&second, Some(&channel.revision))
        .await
        .unwrap();
    store.close().await;
    let store = Store::connect(&url).await.unwrap();
    for (id, cost, rates) in expected {
        let summary = store.llm_call(id).await.unwrap().unwrap();
        let attempts = store.llm_call_attempts(id).await.unwrap();
        assert_eq!(summary.estimated_cost_usd, cost, "{id}");
        assert_eq!(attempts[0].estimated_cost_usd, cost, "{id}");
        let attempt = &attempts[0];
        assert_eq!(attempt.fresh_input_tokens, Some(1_000_000));
        assert_eq!(
            attempt.input_per_million,
            rates.map(|rate| rate.input_per_million)
        );
        assert_eq!(
            attempt.output_per_million,
            rates.map(|rate| rate.output_per_million)
        );
        assert_eq!(
            attempt.cache_read_per_million,
            rates.map(|rate| rate.cache_read_per_million)
        );
        assert_eq!(
            attempt.cache_write_per_million,
            rates.map(|rate| rate.cache_write_per_million)
        );
    }
    let totals = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(totals.unknown_usage_calls, 0);
    assert_eq!(totals.unknown_cost_calls, 1);
    assert_eq!(totals.estimated_cost_usd, 51.75);
    let overrides: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(overrides, 0);
    store.close().await;
}

#[tokio::test]
async fn disabling_and_reenabling_a_model_retains_its_price_across_restart() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("models.db").display());
    let store = Store::connect(&url).await.unwrap();
    let (channel_id, hash) = add_channel(&store, "selected").await;
    let custom = ModelPricing::Custom(RATES);
    assert_eq!(
        store.model_pricing(&hash).await.unwrap(),
        ModelPricing::Inherit
    );
    store.set_model_pricing(&hash, custom).await.unwrap();
    store
        .save_channel(channel("selected", Some(channel_id.clone())), &[])
        .await
        .unwrap();
    store.close().await;
    let store = Store::connect(&url).await.unwrap();
    assert_eq!(store.model_pricing(&hash).await.unwrap(), custom);
    store
        .save_channel(channel("selected", Some(channel_id)), &["shared".into()])
        .await
        .unwrap();
    assert_eq!(store.model_summaries().await.unwrap()[0].model_hash, hash);
    assert_eq!(store.model_pricing(&hash).await.unwrap(), custom);
    store.close().await;
}

#[tokio::test]
async fn invalid_ids_and_rates_cannot_replace_a_saved_price() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("validation.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    let (channel_id, hash) = add_channel(&store, "validation").await;
    let custom = ModelPricing::Custom(RATES);
    store.set_model_pricing(&hash, custom).await.unwrap();
    for id in ["", "missing", "shared", &channel_id] {
        assert!(store.model_pricing(id).await.is_err());
        for pricing in [ModelPricing::Inherit, ModelPricing::Unknown, custom] {
            assert!(store.set_model_pricing(id, pricing).await.is_err());
        }
    }
    for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
        let pricing = ModelPricing::Custom(TokenPricingSettings {
            cache_write_per_million: invalid,
            ..RATES
        });
        assert!(matches!(
            store.set_model_pricing(&hash, pricing).await,
            Err(Error::Config(_))
        ));
    }
    for invalid in ["NULL", "-1", "'invalid'", "x'01'", "1e999", "1e300"] {
        let sql = format!("UPDATE model_pricing SET cache_read_per_million = {invalid}");
        let error = sqlx::query(&sql).execute(store.pool()).await.unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    for id in ["missing", &hash] {
        assert!(
            sqlx::query("INSERT INTO model_pricing(model_hash) VALUES (?)")
                .bind(id)
                .execute(store.pool())
                .await
                .is_err()
        );
    }
    assert_eq!(store.model_pricing(&hash).await.unwrap(), custom);
    store.close().await;
}
