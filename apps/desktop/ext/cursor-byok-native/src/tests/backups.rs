use std::{fs, io::Write, path::Path};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use cursor_server::Error;

use super::{desktop, unopened_fixture};
use crate::{UpgradeBackup, storage::backup_error};

pub(super) fn write_backup_fixtures(folder: &Path) {
    #[cfg(unix)]
    fs::DirBuilder::new().mode(0o700).create(folder).unwrap();
    #[cfg(not(unix))]
    fs::create_dir(folder).unwrap();

    for (name, content) in [
        (
            "v1017-1761234567890-296ea8ea-d1fb-40de-8d6e-4f13346c0570.db",
            "old",
        ),
        (
            "v1018-1761234567891-82efabf3-8fc5-4b8e-ac17-c56376c7755a.db",
            "recent",
        ),
    ] {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        options
            .open(folder.join(name))
            .unwrap()
            .write_all(content.as_bytes())
            .unwrap();
    }
}

#[tokio::test]
async fn upgrade_backups_never_opens_a_gateway_or_creates_a_backup_directory() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    assert_eq!(
        runtime.upgrade_backups().await,
        Err("upgrade backups unavailable".into())
    );
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    runtime.start().await.unwrap();
    let (changes, _stop) = runtime.subscribe().unwrap();
    let folder = directory.path().join("cursor-byok.db.backups");
    assert_eq!(runtime.upgrade_backups().await, Ok(Vec::new()));
    assert!(!folder.exists());

    write_backup_fixtures(&folder);
    assert_eq!(
        runtime.upgrade_backups().await,
        Ok(vec![
            UpgradeBackup {
                version: 1018,
                created_at_ms: 1_761_234_567_891,
                bytes: 6,
            },
            UpgradeBackup {
                version: 1017,
                created_at_ms: 1_761_234_567_890,
                bytes: 3,
            },
        ])
    );
    assert!(!changes.has_changed().unwrap());
    assert_eq!(runtime.snapshot().await.unwrap().call_count, 0);
    runtime.shutdown().await;
    assert_eq!(
        runtime.upgrade_backups().await,
        Err("gateway closed".into())
    );
}

#[tokio::test]
async fn upgrade_backups_hides_io_details_and_distinguishes_limit_errors() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let invalid = directory.path().join("cursor-byok.db.backups");
    fs::write(&invalid, b"not a directory").unwrap();
    assert_eq!(
        runtime.upgrade_backups().await,
        Err("upgrade backups unavailable".into())
    );
    assert_eq!(fs::read(&invalid).unwrap(), b"not a directory");
    assert_eq!(
        backup_error(Error::Store(invalid.display().to_string())),
        "upgrade backups unavailable"
    );
    assert_eq!(
        backup_error(Error::Capacity("internal limit details")),
        "upgrade backup limit exceeded"
    );
    runtime.shutdown().await;
}
