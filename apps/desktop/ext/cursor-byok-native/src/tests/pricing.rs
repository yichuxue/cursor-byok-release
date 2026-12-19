use std::time::Duration;

use cursor_server::store::{ModelPricing as StoredPricing, TokenPricingSettings};
use tokio::time::timeout;

use super::{
    calls::{cancelled_test, completed_test},
    desktop, draft, provider, recorded_calls,
};
use crate::{ModelPricing, ModelPricingSnapshot};

fn pricing(mode: &str) -> ModelPricing {
    ModelPricing {
        mode: mode.into(),
        input_per_million: "0".into(),
        output_per_million: "2.5".into(),
        cache_read_per_million: "1.25".into(),
        cache_write_per_million: "3.75".into(),
    }
}

fn free() -> ModelPricing {
    ModelPricing {
        mode: "custom".into(),
        input_per_million: "0".into(),
        output_per_million: "0".into(),
        cache_read_per_million: "0".into(),
        cache_write_per_million: "0".into(),
    }
}

#[test]
fn damaged_global_prices_are_repairable_but_store_errors_are_not_prices() {
    for settings in [
        serde_json::from_str("{").map_err(Into::into),
        serde_json::from_str("{}").map_err(Into::into),
        Ok(TokenPricingSettings {
            input_per_million: -1.0,
            ..Default::default()
        }),
        Ok(TokenPricingSettings {
            cache_read_per_million: f64::MAX,
            ..Default::default()
        }),
    ] {
        assert_eq!(
            ModelPricing::from_global(settings).unwrap(),
            ModelPricing {
                mode: "unknown".into(),
                ..Default::default()
            }
        );
    }
    let failed = || Err(cursor_server::Error::Store("private details".into()));
    assert_eq!(
        ModelPricing::from_global(failed()).unwrap_err(),
        "model pricing unavailable"
    );
    assert_eq!(
        ModelPricingSnapshot::from_settings(StoredPricing::Inherit, failed()).unwrap_err(),
        "model pricing unavailable"
    );
}

#[test]
fn invalid_global_prices_leave_the_preview_empty_without_hiding_the_override() {
    let model = StoredPricing::Custom(TokenPricingSettings {
        input_per_million: 0.0,
        output_per_million: 2.5,
        cache_read_per_million: 1.25,
        cache_write_per_million: 3.75,
    });
    for global in [
        Ok(TokenPricingSettings {
            input_per_million: -1.0,
            ..Default::default()
        }),
        Ok(TokenPricingSettings {
            output_per_million: f64::MAX,
            ..Default::default()
        }),
        serde_json::from_str("{}").map_err(Into::into),
    ] {
        let snapshot = ModelPricingSnapshot::from_settings(model, global).unwrap();
        assert_eq!(snapshot.model_override, Some(pricing("custom")));
        assert_eq!(
            snapshot.inherited,
            ModelPricing {
                mode: "inherit".into(),
                ..Default::default()
            }
        );
    }
}

#[tokio::test]
async fn pricing_persists_by_channel_model_without_sending() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = provider(false).await;
    for channel in ["North", "South"] {
        runtime
            .save_channel(draft(&url, channel), vec!["local-chat".into()])
            .await?;
    }
    let models = runtime.snapshot().await?.models;
    let first = &models[0].id;
    let second = &models[1].id;
    runtime.set_default(second.clone()).await?;
    assert_eq!(
        runtime.global_pricing().await?,
        ModelPricing::from_global(Ok(TokenPricingSettings::default()))?
    );
    runtime
        .set_global_pricing(ModelPricing {
            mode: "custom".into(),
            input_per_million: "4".into(),
            output_per_million: "18.5".into(),
            cache_read_per_million: "0".into(),
            cache_write_per_million: "5.75".into(),
        })
        .await?;
    let baseline = ModelPricingSnapshot {
        model_override: None,
        inherited: ModelPricing {
            mode: "inherit".into(),
            input_per_million: "4".into(),
            output_per_million: "18.5".into(),
            cache_read_per_million: "0".into(),
            cache_write_per_million: "5.75".into(),
        },
    };
    assert_eq!(runtime.model_pricing(first).await?, baseline);
    runtime.set_model_pricing(first, pricing("custom")).await?;
    assert_eq!(runtime.model_pricing(second).await?, baseline);
    runtime
        .set_model_pricing(second, pricing("unknown"))
        .await?;
    runtime.shutdown().await;
    assert!(runtime.global_pricing().await.is_err());
    assert!(runtime.set_global_pricing(free()).await.is_err());
    assert!(runtime.model_pricing(first).await.is_err());
    assert!(
        runtime
            .set_model_pricing(first, pricing("inherit"))
            .await
            .is_err()
    );

    let reopened = desktop(&directory).await;
    let global = reopened.global_pricing().await?;
    assert_eq!(global.mode, "custom");
    assert_eq!(global.output_per_million, "18.5");
    let custom = reopened.model_pricing(first).await?;
    assert_eq!(custom.model_override, Some(pricing("custom")));
    assert_eq!(custom.inherited, baseline.inherited);
    reopened
        .set_model_pricing(first, pricing("inherit"))
        .await?;
    assert_eq!(reopened.model_pricing(first).await?, baseline);
    let unknown = reopened.model_pricing(second).await?;
    assert_eq!(unknown.inherited, baseline.inherited);
    assert_eq!(
        unknown.model_override,
        Some(ModelPricing {
            mode: "unknown".into(),
            ..Default::default()
        })
    );
    reopened.set_global_pricing(free()).await?;
    assert_eq!(reopened.global_pricing().await?, free());
    assert_eq!(
        reopened.model_pricing(second).await?.model_override,
        unknown.model_override
    );
    assert_eq!(
        reopened.model_pricing(first).await?,
        ModelPricingSnapshot {
            model_override: None,
            inherited: ModelPricing {
                mode: "inherit".into(),
                ..free()
            }
        }
    );
    let snapshot = reopened.snapshot().await?;
    let default = snapshot.models.iter().find(|row| row.is_default).unwrap();
    assert_eq!(&default.id, second);
    assert!(recorded_calls(&reopened).await.is_empty());
    assert!(requests.is_empty());
    reopened.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn changing_global_pricing_preserves_history_and_in_flight_attempts() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (fast_url, mut fast_requests) = provider(false).await;
    let (slow_url, mut slow_requests) = provider(true).await;
    runtime
        .save_channel(draft(&fast_url, "Fast"), vec!["fast".into()])
        .await?;
    runtime
        .save_channel(draft(&slow_url, "Slow"), vec!["slow".into()])
        .await?;
    let models = runtime.snapshot().await?.models;
    let fast = models.iter().find(|model| model.model == "fast").unwrap();
    let slow = models.iter().find(|model| model.model == "slow").unwrap();
    runtime.set_global_pricing(pricing("custom")).await?;
    let original_id = completed_test(runtime.test_model(fast, false).await?);
    let original = recorded_calls(&runtime).await.remove(0);
    assert!(original.id == original_id);
    assert!((original.estimated_cost_usd - 0.0000175).abs() < 1e-12);

    let (result, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(runtime.test_model(slow, false), async {
            slow_requests.recv().await.unwrap();
            runtime.set_global_pricing(free()).await.unwrap();
            runtime.cancel_test();
        })
    })
    .await
    .expect("changing prices blocked an active test");
    let cancelled_id = cancelled_test(result?);
    let free_id = completed_test(runtime.test_model(fast, false).await?);
    assert_eq!(fast_requests.try_recv(), Ok(()));
    assert_eq!(fast_requests.try_recv(), Ok(()));
    assert!(fast_requests.is_empty() && slow_requests.is_empty());
    runtime.shutdown().await;

    let reopened = desktop(&directory).await;
    assert_eq!(reopened.global_pricing().await?, free());
    let calls = recorded_calls(&reopened).await;
    assert_eq!(calls.len(), 3);
    for call in calls {
        let attempts = reopened.call_attempts(call.id.clone()).await?;
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        if call.id == original.id {
            assert_eq!(call.estimated_cost_usd, original.estimated_cost_usd);
            assert_eq!(
                attempt.estimated_cost_usd,
                Some(original.estimated_cost_usd)
            );
            assert_eq!(attempt.output_per_million, Some(2.5));
        } else if call.model == "slow" {
            assert!(call.id == cancelled_id);
            assert_eq!(call.status, "cancelled");
            assert_eq!(attempt.estimated_cost_usd, None);
            assert_eq!(attempt.output_per_million, Some(2.5));
            assert_eq!(attempt.cache_read_per_million, Some(1.25));
            assert_eq!(attempt.cache_write_per_million, Some(3.75));
        } else {
            assert!(call.id == free_id);
            assert_eq!(call.status, "completed");
            assert_eq!(call.estimated_cost_usd, 0.0);
            assert_eq!(attempt.estimated_cost_usd, Some(0.0));
            assert_eq!(attempt.output_per_million, Some(0.0));
        }
    }
    reopened.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn invalid_pricing_and_ids_never_echo_input_or_write() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await?;
    let id = runtime.snapshot().await?.models.remove(0).id;
    runtime.set_model_pricing(&id, pricing("custom")).await?;
    let before = runtime.global_pricing().await?;
    for mode in ["", "inherit", "unknown", "unrecognized"] {
        assert_eq!(
            runtime.set_global_pricing(pricing(mode)).await.unwrap_err(),
            "invalid global pricing mode"
        );
    }
    for field in 0..4 {
        let mut partial = pricing("custom");
        [
            &mut partial.input_per_million,
            &mut partial.output_per_million,
            &mut partial.cache_read_per_million,
            &mut partial.cache_write_per_million,
        ][field]
            .clear();
        assert_eq!(
            runtime.set_global_pricing(partial).await.unwrap_err(),
            "invalid model price"
        );
    }
    let maximum = f64::MAX / i64::MAX as f64 / 4.0;
    for invalid in [
        "",
        " ",
        " 0",
        "0 ",
        "-1",
        "-0",
        "+1",
        "0.1.2",
        "1.",
        ".5",
        "1e3",
        "NaN",
        "Infinity",
        "１",
        &maximum.next_up().to_string(),
        &f64::MAX.to_string(),
        &"9".repeat(400),
        &format!("0.{}1", "0".repeat(400)),
    ] {
        let bad_price = ModelPricing {
            cache_write_per_million: invalid.into(),
            ..pricing("custom")
        };
        assert_eq!(
            runtime
                .set_global_pricing(ModelPricing {
                    input_per_million: invalid.into(),
                    ..pricing("custom")
                })
                .await
                .unwrap_err(),
            "invalid model price"
        );
        assert_eq!(
            runtime.set_model_pricing(&id, bad_price).await.unwrap_err(),
            "invalid model price"
        );
    }
    assert_eq!(runtime.global_pricing().await?, before);
    let invalid = pricing("unrecognized");
    assert_eq!(
        runtime.set_model_pricing(&id, invalid).await.unwrap_err(),
        "invalid model pricing mode"
    );
    assert_eq!(
        runtime.model_pricing("local-chat").await.unwrap_err(),
        "model pricing unavailable"
    );
    assert_eq!(
        runtime
            .set_model_pricing("local-chat", pricing("custom"))
            .await
            .unwrap_err(),
        "model pricing save failed"
    );
    assert_eq!(
        runtime.model_pricing(&id).await?.model_override,
        Some(pricing("custom"))
    );
    let mut valid = pricing("custom");
    valid.cache_write_per_million = maximum.to_string();
    runtime.set_model_pricing(&id, valid).await?;
    assert_eq!(
        runtime
            .model_pricing(&id)
            .await?
            .model_override
            .unwrap()
            .cache_write_per_million,
        maximum.to_string()
    );
    assert!(requests.is_empty());
    runtime.shutdown().await;
    Ok(())
}
