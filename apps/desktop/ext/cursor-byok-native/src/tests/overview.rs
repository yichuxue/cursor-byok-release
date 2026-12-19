use std::{
    future::pending,
    pin::pin,
    task::{Context, Waker},
    time::Duration,
};

use nsh_core::prelude::Instance;
use tokio::time::timeout;

use super::desktop;
use crate::Gateway;

#[tokio::test]
async fn overview_registration_and_cancellation_take_effect_before_dispatch() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let gateway = Instance::new(Gateway {
        runtime: runtime.clone(),
    });

    let first = runtime.start_overview("9").unwrap();
    let second = Gateway::overview(gateway.clone(), 1, 2, vec![], "10".into()).unwrap();
    let cancelled = first.run(runtime.overview(0, 1, vec![])).await;
    assert_eq!(cancelled.err().as_deref(), Some("overview cancelled"));

    let third = runtime.start_overview("11").unwrap();
    drop(second);
    drop(gateway.with(|gateway| gateway.cancel_overview("10".into())));
    let usage = third.run(runtime.overview(0, 1, vec![])).await.unwrap();
    assert_eq!(usage.requests, 0);
    assert!(runtime.start_overview("11").is_err());

    let replaced = runtime.start_overview("12").unwrap();
    let current = runtime.start_overview("13").unwrap();
    drop(replaced);
    drop(gateway.with(|gateway| gateway.cancel_overview("13".into())));
    let cancelled = current.run(runtime.overview(0, 1, vec![])).await;
    assert_eq!(cancelled.err().as_deref(), Some("overview cancelled"));
    runtime.shutdown().await;
}

#[tokio::test]
async fn stale_or_invalid_overview_ids_cannot_disturb_a_valid_read() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let gateway = Instance::new(Gateway {
        runtime: runtime.clone(),
    });
    let active = runtime.start_overview("10").unwrap();
    for invalid in [
        "",
        " ",
        "-1",
        "+10",
        "010",
        "1e1",
        "10 ",
        "10000000000000000",
    ] {
        assert!(Gateway::overview(gateway.clone(), 0, 1, vec![], invalid.into()).is_err());
        assert!(runtime.cancel_overview(invalid).is_err());
    }
    for stale in ["9", "10"] {
        assert!(Gateway::overview(gateway.clone(), 0, 1, vec![], stale.into()).is_err());
    }
    assert!(Gateway::overview(gateway, 1, 0, vec![], "11".into()).is_err());
    runtime.cancel_overview("11").unwrap();
    let usage = active.run(runtime.overview(0, 1, vec![])).await.unwrap();
    assert_eq!(usage.requests, 0);
    let final_read = runtime.start_overview("9999999999999999").unwrap();
    runtime.cancel_overview("9999999999999999").unwrap();
    runtime.cancel_overview("9999999999999999").unwrap();
    let result = final_read.run(runtime.overview(0, 1, vec![])).await;
    assert_eq!(result.err().as_deref(), Some("overview cancelled"));
    runtime.shutdown().await;
}

#[tokio::test]
async fn only_the_latest_overview_can_start_after_a_slow_reader() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let mut context = Context::from_waker(Waker::noop());
    let mut first = pin!(runtime.start_overview("1").unwrap().run(pending()));
    assert!(first.as_mut().poll(&mut context).is_pending());
    let second = runtime.start_overview("2").unwrap();
    let mut queued = pin!(second.run(async { panic!("overlapping overview queries") }));
    assert!(queued.as_mut().poll(&mut context).is_pending());
    let latest = runtime.start_overview("3").unwrap();
    timeout(Duration::from_secs(1), async {
        assert_eq!(queued.await.err().as_deref(), Some("overview cancelled"));
        assert_eq!(first.await.err().as_deref(), Some("overview cancelled"));
    })
    .await
    .expect("superseded overview readers still waiting");
    runtime.cancel_overview("1").unwrap();
    runtime.cancel_overview("2").unwrap();
    let usage = latest.run(runtime.overview(0, 1, vec![])).await.unwrap();
    assert_eq!(usage.calendar.len(), 365);
    runtime.shutdown().await;
}

#[tokio::test]
async fn cancellation_wins_when_the_query_is_already_returning() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let usage = runtime.overview(0, 1, vec![]).await.unwrap();
    let current = runtime.start_overview("1").unwrap();
    let result = current
        .run(async {
            runtime.cancel_overview("1")?;
            Ok(usage)
        })
        .await;
    assert_eq!(result.err().as_deref(), Some("overview cancelled"));
    runtime.shutdown().await;
}

#[tokio::test]
async fn shutdown_interrupts_an_overview_holding_the_gateway_read_lock() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let active = runtime.start_overview("1").unwrap();
    let mut reading = pin!(active.run(async {
        let _gateway = runtime.gateway().await?;
        pending().await
    }));
    assert!(
        reading
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let (outcome, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(reading, runtime.shutdown())
    })
    .await
    .expect("the overview blocked gateway shutdown");
    assert_eq!(outcome.err().as_deref(), Some("overview cancelled"));
    assert!(runtime.start_overview("2").is_err());
}
