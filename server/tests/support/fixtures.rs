//! Provides isolated stores for integration tests.
#![allow(dead_code)]

#[path = "credentials.rs"]
pub mod credentials;

use cursor_server::store::Store;

pub async fn temp_store() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = credentials::provision(directory.path(), &url).await;
    (directory, store)
}
