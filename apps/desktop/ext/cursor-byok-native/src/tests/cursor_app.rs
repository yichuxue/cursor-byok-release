use std::time::Duration;

use tokio::{sync::watch, time::timeout};

use super::desktop;
use crate::cursor_app::{Observer, Status, observations};

#[test]
fn only_losing_every_original_instance_requires_revalidation() {
    let (observe, mut updates) = observations();
    observe(vec![11, 12]);
    assert_eq!(updates.borrow_and_update().state, "multiple");
    observe(vec![12, 11]);
    assert!(!updates.has_changed().unwrap());
    observe(vec![12, 13]);
    assert!(!updates.has_changed().unwrap());
    observe(vec![13, 14]);
    assert_eq!(updates.borrow_and_update().generation, 1);
    observe(vec![14]);
    assert_eq!(updates.borrow_and_update().state, "running");
    observe(vec![15]);
    assert_eq!(updates.borrow_and_update().generation, 2);
    observe(Vec::new());
    assert_eq!(updates.borrow_and_update().state, "stopped");
    observe(Vec::new());
    assert!(!updates.has_changed().unwrap());
    observe(vec![16]);
    assert_eq!(updates.borrow().generation, 3);
}

async fn expect_state_change(states: &mut watch::Receiver<&'static str>, expected: &str) {
    timeout(Duration::from_secs(3), states.changed())
        .await
        .expect("Cursor state notification timed out")
        .unwrap();
    assert_eq!(*states.borrow_and_update(), expected);
}

#[tokio::test]
async fn instance_count_changes_only_notify_cursor_subscribers_until_the_editor_exits() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (observe, updates) = observations();
    let mut states = runtime.cursor_states();
    assert_eq!(*states.borrow(), "unknown");
    observe(vec![11]);
    runtime
        .attach_cursor_observer(Observer::simulated(updates))
        .await
        .unwrap();
    expect_state_change(&mut states, "running").await;
    let (mut changes, _stop) = runtime.subscribe().unwrap();

    observe(vec![11, 12]);
    expect_state_change(&mut states, "multiple").await;
    assert!(!changes.has_changed().unwrap());
    drop(states);
    let mut states = runtime.cursor_states();
    assert_eq!(*states.borrow(), "multiple");

    observe(Vec::new());
    expect_state_change(&mut states, "stopped").await;
    timeout(Duration::from_secs(3), changes.changed())
        .await
        .expect("gateway did not invalidate the previous editor session")
        .unwrap();

    runtime.set_cursor_enabled(false, None).await.unwrap();
    expect_state_change(&mut states, "unknown").await;
    assert_eq!(*runtime.cursor_states().borrow(), "unknown");
    assert!(!runtime.snapshot().await.unwrap().cursor_enabled);
    runtime.shutdown().await;
}

#[tokio::test]
async fn stopping_or_quitting_detaches_the_old_observer() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let running = Status {
        state: "running",
        generation: 0,
    };
    let stopped = Status {
        state: "stopped",
        generation: 1,
    };
    let (old, initial) = watch::channel(running);
    runtime
        .attach_cursor_observer(Observer::simulated(initial))
        .await
        .unwrap();
    runtime.set_cursor_enabled(false, None).await.unwrap();
    let (current, next) = watch::channel(running);
    runtime
        .attach_cursor_observer(Observer::simulated(next))
        .await
        .unwrap();
    old.send_replace(stopped);
    timeout(Duration::from_secs(3), old.closed()).await.unwrap();
    let mut states = runtime.cursor_states();
    assert_eq!(*states.borrow(), "running");
    current.send(stopped).unwrap();
    expect_state_change(&mut states, "stopped").await;
    runtime.shutdown().await;
    timeout(Duration::from_secs(3), current.closed())
        .await
        .unwrap();
    assert!(runtime.set_cursor_enabled(true, None).await.is_err());
}
