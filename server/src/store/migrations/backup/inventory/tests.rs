use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt, PermissionsExt};

use crate::{
    store::{
        migrations::{sidecar_path, upgrade_tests::old_database},
        Store,
    },
    Error,
};

const ID: &str = "01234567-89ab-4def-8123-456789abcdef";
const LAST_MS: i64 = 8_640_000_000_000_000;

async fn open(path: &Path) -> Store {
    Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap()
}

fn folder(database: &Path) -> PathBuf {
    let path = sidecar_path(database, ".backups");
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(&path).unwrap();
    path
}

fn sample(path: &Path, data: &[u8]) {
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).unwrap().write_all(data).unwrap();
}

fn name(version: i64, created: i64) -> String {
    format!("v{version:04}-{created}-{ID}.db")
}

async fn inventory(store: &Store) -> Vec<(i64, i64, i64)> {
    store
        .upgrade_backups()
        .await
        .unwrap()
        .into_iter()
        .map(|backup| (backup.version, backup.created_at_ms, backup.bytes))
        .collect()
}

async fn assert_unavailable(store: &Store) {
    let error = store.upgrade_backups().await.unwrap_err();
    assert!(
        matches!(error, Error::Store(message) if message == "upgrade backup inventory unavailable")
    );
}

#[tokio::test]
async fn a_real_forward_migration_lists_only_the_original_version_time_and_size() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("local sample.db");
    let original = old_database(&path, 1018).await;
    sqlx::query(
        r#"INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
           VALUES('private_fixture', '"hidden sample"', 1)"#,
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let store = open(&path).await;
    let backups = store.upgrade_backups().await.unwrap();
    assert_eq!(backups.len(), 1);
    let backup = &backups[0];
    assert_eq!(backup.version, 1018);
    assert!(backup.created_at_ms > 0);
    assert!(backup.bytes > 0);
    let files = fs::read_dir(sidecar_path(&path, ".backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let filename = files[0].file_name().unwrap().to_str().unwrap();
    let suffix = filename
        .strip_prefix(&format!("v1018-{}-", backup.created_at_ms))
        .unwrap()
        .strip_suffix(".db")
        .unwrap();
    let id = uuid::Uuid::parse_str(suffix).unwrap();
    assert_eq!(id.get_version_num(), 4);
    assert_eq!(id.to_string(), suffix);
    assert_eq!(files[0].metadata().unwrap().len(), backup.bytes as u64);
    assert_eq!(
        serde_json::to_value(backup).unwrap(),
        serde_json::json!({
            "version": 1018, "created_at_ms": backup.created_at_ms, "bytes": backup.bytes
        })
    );
    assert_eq!(store.upgrade_backups().await.unwrap(), backups);
    store.close().await;
    let reopened = open(&path).await;
    assert_eq!(reopened.upgrade_backups().await.unwrap(), backups);
    reopened.close().await;
}

#[tokio::test]
async fn missing_empty_and_memory_inventories_do_not_create_or_share_directories() {
    let directory = tempfile::tempdir().unwrap();
    let first_path = directory.path().join("same.db");
    let second_path = directory.path().join("same.dev.db");
    let first = open(&first_path).await;
    let second = open(&second_path).await;
    assert!(inventory(&first).await.is_empty());
    assert!(!sidecar_path(&first_path, ".backups").exists());
    let first_dir = folder(&first_path);
    let second_dir = folder(&second_path);
    sample(&first_dir.join(name(4, 20)), b"first");
    assert!(inventory(&second).await.is_empty());
    sample(&second_dir.join(name(9, 50)), b"second");
    assert_eq!(inventory(&first).await, [(4, 20, 5)]);
    assert_eq!(inventory(&second).await, [(9, 50, 6)]);
    let memory = Store::connect("sqlite::memory:").await.unwrap();
    assert!(inventory(&memory).await.is_empty());
    memory.close().await;
    first.close().await;
    second.close().await;
}

#[tokio::test]
async fn accepts_only_finished_canonical_names_for_known_migrations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("names.db");
    let store = open(&path).await;
    let backups = folder(&path);
    let partial = backups.join(format!("v1018-7-{ID}.partial"));
    sample(&partial, b"partial");
    sample(&backups.join(name(1018, 8)), b"");
    fs::create_dir(backups.join(name(1018, 9))).unwrap();
    for invalid in [
        name(0, 11),
        name(999, 12),
        name(1018, 0),
        name(1018, -1),
        name(1018, LAST_MS + 1),
        format!("v1-13-{ID}.db"),
        format!("v00001-14-{ID}.db"),
        format!("v0001-015-{ID}.db"),
        format!("v0001-+16-{ID}.db"),
        format!("v0001-999999999999999999999999-{ID}.db"),
        format!("V0001-17-{ID}.db"),
        format!("v0001-18-{ID}.DB"),
        format!("v0001-19-{ID}.db-wal"),
        format!("v0001-20-{}.db", ID.to_ascii_uppercase()),
        format!("v0001-21-{}.db", ID.replace('-', "")),
        format!("v0001-22-{}.db", ID.replace("4def", "1def")),
        format!("v0001-23-{}.db", ID.replace("8123", "0123")),
        format!("v0001-24-{ID}-extra.db"),
        "unrelated.db".into(),
    ] {
        sample(&backups.join(invalid), b"ignored");
    }
    sample(&backups.join(name(1, 1)), b"a");
    sample(&backups.join(name(1018, LAST_MS)), b"bc");
    let before = fs::read_dir(&backups).unwrap().count();
    assert_eq!(inventory(&store).await, [(1018, LAST_MS, 2), (1, 1, 1)]);
    assert_eq!(fs::read_dir(&backups).unwrap().count(), before);
    assert_eq!(partial.metadata().unwrap().len(), 7);
    store.close().await;
}

#[tokio::test]
async fn sorts_by_numeric_time_then_version_then_bytes_without_deduplicating() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ordered.db");
    let store = open(&path).await;
    let backups = folder(&path);
    for (version, created, size) in [(1, 10, 3), (1000, 9, 4), (4, 10, 2), (4, 10, 5), (4, 10, 2)] {
        let file = format!("v{version:04}-{created}-{}.db", uuid::Uuid::new_v4());
        sample(&backups.join(file), &vec![b'x'; size]);
    }
    assert_eq!(
        inventory(&store).await,
        [(4, 10, 5), (4, 10, 2), (4, 10, 2), (1, 10, 3), (1000, 9, 4)]
    );
    store.close().await;
}

#[tokio::test]
async fn non_directory_is_reported_without_its_path_and_hard_links_are_skipped() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("private.db");
    let store = open(&path).await;
    let blocked = sidecar_path(&path, ".backups");
    sample(&blocked, b"file");
    assert_unavailable(&store).await;
    let original = directory.path().join("original");
    fs::rename(&blocked, &original).unwrap();
    let backups = folder(&path);
    fs::hard_link(&original, backups.join(name(1, 2))).unwrap();
    sample(&backups.join(name(1, 3)), b"ok");
    assert_eq!(inventory(&store).await, [(1, 3, 2)]);
    store.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_linked_directories_and_skips_symlinked_entries() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("links.db");
    let store = open(&path).await;
    let target = folder(&directory.path().join("elsewhere.db"));
    let candidate = target.join(name(1, 1));
    sample(&candidate, b"outside");
    let link = sidecar_path(&path, ".backups");
    symlink(&target, &link).unwrap();
    assert_unavailable(&store).await;
    fs::rename(&link, directory.path().join("outside-link")).unwrap();
    let backups = folder(&path);
    symlink(&candidate, backups.join(name(1, 2))).unwrap();
    symlink(directory.path().join("absent"), backups.join(name(1, 3))).unwrap();
    sample(&backups.join(name(1, 4)), b"ok");
    assert_eq!(inventory(&store).await, [(1, 4, 2)]);
    store.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn enforces_private_modes_and_never_reads_or_changes_backup_contents() {
    use std::{fs::FileTimes, time::UNIX_EPOCH};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("permissions.db");
    let store = open(&path).await;
    let backups = folder(&path);
    let unreadable = backups.join(name(4, 1));
    sample(&unreadable, b"arbitrary non-database bytes");
    File::options()
        .write(true)
        .open(&unreadable)
        .unwrap()
        .set_times(FileTimes::new().set_accessed(UNIX_EPOCH))
        .unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o200)).unwrap();
    let before = unreadable.metadata().unwrap();
    for (number, mode) in [(2, 0o640), (3, 0o601), (4, 0o620)] {
        let public = backups.join(name(4, number));
        sample(&public, b"untrusted");
        fs::set_permissions(public, fs::Permissions::from_mode(mode)).unwrap();
    }
    for mode in [0o750, 0o701] {
        fs::set_permissions(&backups, fs::Permissions::from_mode(mode)).unwrap();
        assert_unavailable(&store).await;
    }
    fs::set_permissions(&backups, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(inventory(&store).await, [(4, 1, before.len() as i64)]);
    let after = unreadable.metadata().unwrap();
    assert_eq!(before.accessed().unwrap(), after.accessed().unwrap());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_eq!(before.permissions(), after.permissions());
    store.close().await;
}

#[tokio::test]
async fn rejects_oversized_inventories_instead_of_returning_partial_results() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("limits.db");
    let store = open(&path).await;
    let backups = folder(&path);
    for number in 1..=1000 {
        sample(&backups.join(name(4, number)), b"x");
    }
    assert_eq!(inventory(&store).await.len(), 1000);
    let last = backups.join(name(4, 1001));
    sample(&last, b"x");
    assert!(matches!(
        store.upgrade_backups().await,
        Err(Error::Capacity(_))
    ));
    fs::rename(&last, last.with_extension("partial")).unwrap();
    for number in 1002..=4096 {
        File::create_new(backups.join(format!("ignored-{number}"))).unwrap();
    }
    assert_eq!(inventory(&store).await.len(), 1000);
    File::create_new(backups.join("one-more")).unwrap();
    assert!(matches!(
        store.upgrade_backups().await,
        Err(Error::Capacity(_))
    ));
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 4097);
    store.close().await;
}

#[test]
fn bounds_file_metadata_and_stops_before_probing_invalid_or_expired_entries() {
    use std::time::{Duration, Instant};

    let mut scan = super::Inventory {
        deadline: Instant::now() + Duration::from_secs(5),
        scanned: 0,
        backups: Vec::new(),
    };
    for invalid in [None, Some("private.partial"), Some("private.db")] {
        scan.visit(invalid, || panic!("invalid name reached metadata"))
            .unwrap();
    }
    let valid = name(4, 123);
    for bytes in [-1, 0, 9_007_199_254_740_991, 9_007_199_254_740_992] {
        scan.visit(Some(&valid), || Ok(Some(bytes))).unwrap();
    }
    assert_eq!(scan.backups.len(), 1);
    assert_eq!(scan.backups[0].bytes, 9_007_199_254_740_991);
    scan.deadline = Instant::now();
    let expired = scan.visit(Some(&valid), || panic!("expired scan reached metadata"));
    assert!(matches!(expired, Err(Error::Store(_))));
}
