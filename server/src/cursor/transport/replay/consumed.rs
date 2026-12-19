use super::*;

#[tokio::test]
async fn shared_capacity_serves_a_current_reader_after_the_prefix_is_evicted() {
    let replay = Arc::new(Replay::new(2, 6));
    let other = Arc::new(Replay::with_budget(replay.budget.clone()));
    assert!(other.emit(Bytes::from_static(b"ok")));
    let mut fast = replay.subscribe();
    for text in ["a", "b", "one", "two"] {
        assert!(replay.emit(Bytes::from(text)), "rejected {text}");
        assert_eq!(fast.recv().await.unwrap(), text);
    }
    assert!(!replay.overflow.is_cancelled());
    assert_eq!(replay.budget.available_permits(), 4);
    assert_eq!(other.subscribe().recv().await.unwrap(), "ok");
}

#[tokio::test]
async fn the_first_eviction_frees_consumed_frames_before_reserving_the_new_frame() {
    let replay = Arc::new(Replay::new(2, 6));
    let other = Arc::new(Replay::with_budget(replay.budget.clone()));
    assert!(other.emit(Bytes::from_static(b"old")));
    let mut fast = replay.subscribe();
    for text in ["a", "bb"] {
        assert!(replay.emit(Bytes::from(text)));
        assert_eq!(fast.recv().await.unwrap(), text);
    }
    assert_eq!(replay.budget.available_permits(), 0);
    let mut resumed = replay.subscribe();
    assert_eq!(resumed.recv().await.unwrap(), "a");
    assert_eq!(resumed.recv().await.unwrap(), "bb");
    assert!(replay.emit(Bytes::from_static(b"new")));
    assert_eq!(fast.recv().await.unwrap(), "new");
    assert_eq!(replay.budget.available_permits(), 0);
    assert_eq!(resumed.recv().await.unwrap(), "new");
    assert_eq!(replay.budget.available_permits(), 3);
}

#[tokio::test]
async fn dropping_the_slowest_reader_frees_only_frames_consumed_by_all_others() {
    let replay = Arc::new(Replay::new(3, 12));
    let mut fast = replay.subscribe();
    let mut middle = replay.subscribe();
    let mut slow = replay.subscribe();
    for text in ["a", "bb", "ccc"] {
        assert!(replay.emit(Bytes::from(text)));
        assert_eq!(fast.recv().await.unwrap(), text);
    }
    assert_eq!(middle.recv().await.unwrap(), "a");
    assert_eq!(middle.recv().await.unwrap(), "bb");
    assert_eq!(slow.recv().await.unwrap(), "a");
    assert!(replay.emit(Bytes::from_static(b"dddd")));
    assert_eq!(fast.recv().await.unwrap(), "dddd");
    assert_eq!(replay.budget.available_permits(), 3);
    drop(slow);
    assert_eq!(replay.budget.available_permits(), 5);
    assert_eq!(middle.recv().await.unwrap(), "ccc");
    assert_eq!(replay.budget.available_permits(), 8);
    assert_eq!(middle.recv().await.unwrap(), "dddd");
    assert_eq!(replay.budget.available_permits(), 12);
    assert!(replay.close());
    assert_eq!(fast.recv().await, None);
    assert_eq!(middle.recv().await, None);
}
