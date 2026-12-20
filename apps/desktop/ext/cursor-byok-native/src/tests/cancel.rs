use std::time::Duration;

use tokio::time::timeout;

use super::{
    call_query,
    calls::{cancelled_test, completed_test},
    desktop, draft, provider, recorded_calls,
};
use crate::{CallQuery, ModelLimits};

#[tokio::test]
async fn stopping_before_the_first_poll_sends_nothing_and_allows_a_new_test() {
    timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let runtime = desktop(&directory).await;
        let (url, mut requests) = provider(false).await;
        runtime
            .save_channel(draft(&url, "Local"), vec!["fast".into()])
            .await
            .unwrap();
        let model = runtime.snapshot().await.unwrap().models.remove(0);

        let pending = runtime.test_model(&model);
        runtime.cancel_test();
        let receipt = pending.await.unwrap();
        assert_eq!(receipt.status, "cancelled");
        assert!(receipt.call_id.is_empty());
        assert!(receipt.metrics.is_none());
        assert!(receipt.issue.is_none());
        assert!(requests.is_empty());
        assert!(recorded_calls(&runtime).await.is_empty());

        let call_id = completed_test(runtime.test_model(&model).await.unwrap());
        assert_eq!(requests.try_recv(), Ok(()));
        let calls = recorded_calls(&runtime).await;
        assert_eq!(calls.len(), 1);
        assert!(calls[0].id == call_id);
        assert_eq!(calls[0].status, "completed");
        runtime.shutdown().await;
        assert!(requests.is_empty());
    })
    .await
    .expect("immediately stopping a test or retrying timed out");
}

#[tokio::test]
async fn repeated_cancellation_stops_only_the_current_model_test() {
    timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let runtime = desktop(&directory).await;
        let (url, mut requests) = provider(true).await;
        runtime
            .save_channel(draft(&url, "Local"), vec!["slow".into()])
            .await
            .unwrap();
        let initial = runtime.snapshot().await.unwrap().models.remove(0);
        runtime
            .set_model_limits(
                &initial.id,
                &initial.test_version,
                ModelLimits {
                    max_output_tokens: "8192".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let slow = runtime.snapshot().await.unwrap().models.remove(0);

        let (result, call_id) = tokio::join!(runtime.test_model(&slow), async {
            requests.recv().await.unwrap();
            let mut active = recorded_calls(&runtime).await;
            assert_eq!(active.len(), 1);
            let call = active.remove(0);
            assert_eq!(call.status, "running");
            assert_eq!(call.route, "model_test");
            assert!(call.conversation_id.is_empty());
            let attempts = runtime.call_attempts(call.id.clone()).await.unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].number, 1);
            assert_eq!(attempts[0].status, "running");
            assert_eq!(attempts[0].send_state, "send_started");
            assert_eq!(attempts[0].max_output_tokens, Some(8192));
            assert!(attempts[0].started_at_ms.is_some());
            assert!(attempts[0].response_at_ms.is_none());
            assert!(attempts[0].finished_at_ms.is_none());
            assert!(attempts[0].http_status.is_none());
            runtime.cancel_test();
            runtime.cancel_test();
            call.id
        });
        assert!(cancelled_test(result.unwrap()) == call_id);
        let cancelled = recorded_calls(&runtime).await;
        assert_eq!(cancelled.len(), 1);
        assert_eq!(cancelled[0].id, call_id);
        assert_eq!(cancelled[0].status, "cancelled");
        assert!(cancelled[0].conversation_id.is_empty());
        let attempts = runtime.call_attempts(call_id.clone()).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, "cancelled");
        assert_eq!(attempts[0].send_state, "send_started");
        assert_eq!(attempts[0].max_output_tokens, Some(8192));
        assert_eq!(attempts[0].output_tokens, None);
        assert!(attempts[0].response_at_ms.is_none());
        assert!(attempts[0].finished_at_ms.is_some());
        let start = cancelled[0].created_ms;
        let usage = runtime.overview(start, start + 1, vec![]).await.unwrap();
        assert_eq!((usage.requests, usage.cancelled, usage.failed), (1, 1, 0));
        assert_eq!(usage.unknown_usage_calls, 1);
        assert_eq!((usage.input_calls, usage.output_calls), (0, 0));
        assert_eq!((usage.cache_read_calls, usage.cache_write_calls), (0, 0));
        assert_eq!(usage.cache_hit_calls, 0);
        assert_eq!(usage.cache_hit_rate, None);
        assert_eq!(usage.unknown_cost_calls, 1);
        assert_eq!(usage.series[0].unknown_usage_calls, 1);
        assert!(requests.is_empty());

        let (next_url, mut next_requests) = provider(false).await;
        runtime
            .save_channel(draft(&next_url, "Next"), vec!["fast".into()])
            .await
            .unwrap();
        let models = runtime.snapshot().await.unwrap().models;
        let fast = models.into_iter().find(|row| row.model == "fast").unwrap();
        runtime.cancel_test();
        let next_id = completed_test(runtime.test_model(&fast).await.unwrap());
        assert!(next_id != call_id);
        assert_eq!(next_requests.try_recv(), Ok(()));
        let calls = recorded_calls(&runtime).await;
        assert_eq!(calls.len(), 2);
        let completed = calls.iter().find(|call| call.model == "fast").unwrap();
        assert!(completed.id == next_id);
        assert_eq!(completed.status, "completed");
        assert!(completed.conversation_id.is_empty());
        let filtered = runtime
            .call_page(CallQuery {
                page: 2,
                status: "cancelled".into(),
                search: "Model test".into(),
                routes: vec!["model_test".into()],
                ..call_query()
            })
            .await
            .unwrap();
        assert_eq!((filtered.page, filtered.total), (1, 1));
        assert_eq!(filtered.calls[0].id, call_id);
        runtime.shutdown().await;
        assert!(requests.is_empty());
        assert!(next_requests.is_empty());
    })
    .await
    .expect("cancelling a pending test or starting the next test timed out");
}

#[tokio::test]
async fn distinct_models_test_concurrently_with_per_model_and_global_cancellation() {
    timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let runtime = desktop(&directory).await;
        let (slow_url, mut slow_requests) = provider(true).await;
        let (fast_url, mut fast_requests) = provider(false).await;
        runtime
            .save_channel(
                draft(&slow_url, "Slow"),
                vec!["slow-a".into(), "slow-b".into()],
            )
            .await
            .unwrap();
        runtime
            .save_channel(draft(&fast_url, "Fast"), vec!["fast-c".into()])
            .await
            .unwrap();
        let models = runtime.snapshot().await.unwrap().models;
        let slow_a = models.iter().find(|row| row.model == "slow-a").unwrap();
        let slow_b = models.iter().find(|row| row.model == "slow-b").unwrap();
        let fast_c = models.iter().find(|row| row.model == "fast-c").unwrap();

        // Start slow_a and verify fast_c runs and completes while slow_a is still in flight,
        // while a duplicate test of slow_a is rejected.
        let (slow_result, (fast_receipt, duplicate_err)) =
            tokio::join!(runtime.test_model(slow_a), async {
                slow_requests.recv().await.unwrap();
                let duplicate = runtime.test_model(slow_a).await;
                let fast = runtime.test_model(fast_c).await;
                runtime.cancel_model_test(&slow_a.id);
                (fast, duplicate)
            });
        assert_eq!(duplicate_err.err().as_deref(), Some("test in progress"));
        completed_test(fast_receipt.unwrap());
        cancelled_test(slow_result.unwrap());
        assert_eq!(fast_requests.try_recv(), Ok(()));

        // Start slow_a and slow_b concurrently; cancel_model_test cancels only slow_a,
        // then global cancel_test cancels slow_b.
        let (res_a, res_b, _) = tokio::join!(
            runtime.test_model(slow_a),
            runtime.test_model(slow_b),
            async {
                slow_requests.recv().await.unwrap();
                slow_requests.recv().await.unwrap();
                runtime.cancel_model_test(&slow_a.id);
                runtime.cancel_test();
            }
        );
        cancelled_test(res_a.unwrap());
        cancelled_test(res_b.unwrap());

        runtime.shutdown().await;
    })
    .await
    .expect("concurrent model testing timed out");
}
