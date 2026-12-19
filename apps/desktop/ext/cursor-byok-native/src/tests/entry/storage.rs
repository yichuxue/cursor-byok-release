use super::{launch, quit};

#[test]
fn upgrade_backups_refreshes_an_empty_list_without_exposing_file_names() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut app = launch(&directory)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-settings")?;
    app.wait_for("backups-open")?;
    app.press("backups-open")?;
    app.wait_for("backups-empty")?;
    let folder = directory.path().join("gateway/cursor-byok.db.backups");
    assert!(!folder.exists());
    crate::tests::backups::write_backup_fixtures(&folder);
    app.press("backups-refresh")?;
    app.wait_for("backups-entry-0")?;
    app.wait_for("backups-entry-1")?;
    assert!(app.shows("1018"));
    assert!(app.shows("2025-10-23 15:49:27.891"));
    assert!(app.shows("6"));
    assert!(!app.screen().matches("backups-empty")?);
    let visible = app.screen().texts().join("\n");
    assert!(!visible.contains("cursor-byok.db.backups"));
    assert!(!visible.contains("82efabf3-8fc5-4b8e-ac17-c56376c7755a"));
    assert!(app.screen().file_requests().is_empty());
    app.press("backups-close")?;
    app.wait_for("backups-open")?;
    quit(app)
}

#[test]
fn storage_preview_blocks_cleanup_for_entire_history_and_empty_ranges() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut app = launch(&directory)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-settings")?;
    app.wait_for("storage-preview")?;
    app.press("storage-preview")?;
    app.wait_for("Read-only preview complete. No data was deleted.")?;
    app.wait_for("storage-blocked")?;
    assert!(!app.screen().matches("storage-prepare")?);
    assert!(!app.screen().matches("storage-confirm")?);
    assert!(
        app.screen()
            .matches("0 matching calls · 0 matching traces")?
    );
    assert!(app.screen().matches("0 logical content bytes")?);
    app.press("storage-scope-all")?;
    app.press("storage-days-30")?;
    app.press("storage-preview")?;
    app.wait_for("Read-only preview complete. No data was deleted.")?;
    app.wait_for("No records to clean up in this range.")?;
    assert!(!app.screen().matches("storage-prepare")?);
    assert!(!app.screen().matches("storage-confirm")?);
    assert!(
        app.screen()
            .matches("0 matching calls · 0 matching traces")?
    );
    assert!(app.screen().file_requests().is_empty());
    quit(app)?;
    Ok(())
}
