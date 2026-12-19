#[cfg(any(target_os = "linux", all(test, unix)))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod mount;
#[cfg(windows)]
mod windows;

use std::{path::PathBuf, time::Duration};

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Error, Result};

#[derive(Clone, Default)]
pub struct Credentials(Backend);

#[derive(Clone, Default)]
enum Backend {
    #[default]
    Unavailable,
    System,
    Mount {
        root: PathBuf,
        writable: bool,
    },
    #[cfg(test)]
    Fixture(std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, String>>>),
}

impl Credentials {
    pub fn system() -> Self {
        Self(Backend::System)
    }

    pub fn mount(root: PathBuf) -> Self {
        Self(Backend::Mount {
            root,
            writable: false,
        })
    }

    pub fn provision(root: PathBuf) -> Self {
        Self(Backend::Mount {
            root,
            writable: true,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self(Backend::Fixture(Default::default()))
    }

    #[cfg(test)]
    pub(super) fn fixture_count(&self) -> usize {
        match &self.0 {
            Backend::Fixture(values) => values.lock().len(),
            _ => 0,
        }
    }

    pub(super) fn validate_for_storage(&self, value: &str) -> Result<()> {
        validate(value)?;
        #[cfg(windows)]
        if matches!(self.0, Backend::System) && value.len() > windows::MAX_SYSTEM_BYTES {
            return Err(Error::CredentialsUnavailable);
        }
        Ok(())
    }

    pub(super) async fn read(&self, id: &str) -> Result<String> {
        if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
            return Err(Error::CredentialsUnavailable);
        }
        let value = match &self.0 {
            Backend::Unavailable => return Err(Error::CredentialsUnavailable),
            #[cfg(test)]
            Backend::Fixture(values) => values
                .lock()
                .get(id)
                .cloned()
                .ok_or(Error::CredentialsUnavailable),
            #[cfg(target_os = "linux")]
            Backend::System => linux::read(id).await,
            backend => {
                let backend = backend.clone();
                let id = id.to_owned();
                protected_io(move || backend.read_blocking(&id)).await
            }
        }
        .map_err(|_| Error::CredentialsUnavailable)?;
        validate(&value)?;
        Ok(value)
    }

    pub(super) async fn save(&self, value: &str) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        self.create_new(&id, value).await?;
        Ok(id)
    }

    pub(super) async fn delete(&self, id: &str) -> Result<()> {
        if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
            return Err(Error::CredentialsUnavailable);
        }
        match &self.0 {
            Backend::Unavailable
            | Backend::Mount {
                writable: false, ..
            } => return Err(Error::CredentialsUnavailable),
            #[cfg(test)]
            Backend::Fixture(values) => {
                values.lock().remove(id);
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Backend::System => linux::delete(id).await,
            backend => {
                let backend = backend.clone();
                let id = id.to_owned();
                protected_io(move || backend.delete_blocking(&id)).await
            }
        }
        .map_err(|_| Error::CredentialsUnavailable)
    }

    pub(super) async fn delete_best_effort(&self, id: &str) {
        if id.is_empty() {
            return;
        }
        if self.delete(id).await.is_err() {
            tracing::warn!("best-effort credential cleanup failed");
        }
    }

    async fn create_new(&self, id: &str, value: &str) -> Result<()> {
        self.validate_for_storage(value)?;
        match &self.0 {
            Backend::Unavailable
            | Backend::Mount {
                writable: false, ..
            } => return Err(Error::CredentialsUnavailable),
            #[cfg(test)]
            Backend::Fixture(values) => {
                values.lock().insert(id.to_owned(), value.to_owned());
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Backend::System => linux::create(id, value).await,
            backend => {
                let backend = backend.clone();
                let reference = id.to_owned();
                let secret = Zeroizing::new(value.to_owned());
                protected_io(move || backend.create_blocking(&reference, &secret)).await
            }
        }
        .map_err(|_| Error::CredentialsUnavailable)?;
        if Zeroizing::new(self.read(id).await?).as_str() != value {
            return Err(Error::CredentialsUnavailable);
        }
        Ok(())
    }
}

async fn protected_io<Value: Send + 'static>(
    operation: impl FnOnce() -> Result<Value> + Send + 'static,
) -> Result<Value> {
    tokio::time::timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(operation),
    )
    .await
    .map_err(|_| Error::CredentialsUnavailable)?
    .map_err(|_| Error::CredentialsUnavailable)?
}

pub(super) fn validate(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 64 * 1024
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(Error::CredentialsUnavailable);
    }
    Ok(())
}

impl Backend {
    fn read_blocking(&self, id: &str) -> Result<String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::System => macos::read(id),
            #[cfg(windows)]
            Self::System => windows::read(id),
            #[cfg(unix)]
            Self::Mount { root, .. } => mount::read(root, id),
            #[cfg(windows)]
            Self::Mount { root, .. } => windows::read_mount(root, id),
            _ => Err(Error::CredentialsUnavailable),
        }
    }

    fn create_blocking(&self, id: &str, value: &str) -> Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Self::System => macos::create(id, value),
            #[cfg(windows)]
            Self::System => windows::create(id, value),
            #[cfg(unix)]
            Self::Mount {
                root,
                writable: true,
            } => mount::create(root, id, value),
            #[cfg(windows)]
            Self::Mount {
                root,
                writable: true,
            } => windows::create_mount(root, id, value),
            _ => Err(Error::CredentialsUnavailable),
        }
    }

    fn delete_blocking(&self, id: &str) -> Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Self::System => macos::delete(id),
            #[cfg(windows)]
            Self::System => windows::delete(id),
            #[cfg(unix)]
            Self::Mount {
                root,
                writable: true,
            } => mount::delete(root, id),
            #[cfg(windows)]
            Self::Mount {
                root,
                writable: true,
            } => windows::delete_mount(root, id),
            _ => Err(Error::CredentialsUnavailable),
        }
    }
}
