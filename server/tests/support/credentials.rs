use std::{
    fs::DirBuilder,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;

use cursor_server::store::{Credentials, Store};

pub fn path(directory: &Path) -> PathBuf {
    directory.join("credentials")
}

pub async fn provision(directory: &Path, database: &str) -> Store {
    let root = path(directory);
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(&root).unwrap();
    Store::connect_with_credentials(database, Credentials::provision(root))
        .await
        .unwrap()
}

pub async fn mount(directory: &Path, database: &str) -> Store {
    Store::connect_with_credentials(database, Credentials::mount(path(directory)))
        .await
        .unwrap()
}
