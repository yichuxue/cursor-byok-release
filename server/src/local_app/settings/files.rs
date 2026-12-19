use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use crate::{Error, Result};

pub(super) fn read(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(fs::read_to_string(path)?)),
        Ok(_) => Err(Error::Config(
            "expected a regular Cursor settings file".into(),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) struct Change {
    path: PathBuf,
    pub(super) before: Option<String>,
    pub(super) after: Option<String>,
}

impl Change {
    pub(super) fn load(path: PathBuf) -> Result<Self> {
        let before = read(&path)?;
        Ok(Self {
            path,
            before,
            after: None,
        })
    }

    pub(super) fn text(&self) -> &str {
        self.before.as_deref().unwrap_or_default()
    }

    pub(super) fn followed_by(&self, text: String) -> Self {
        Self {
            path: self.path.clone(),
            before: self.after.clone(),
            after: Some(text),
        }
    }

    fn replace(&self, expected: Option<&str>, next: Option<&str>) -> Result<()> {
        let check = || -> Result<()> {
            if read(&self.path)?.as_deref() != expected {
                return Err(Error::Config(
                    "Cursor settings changed during update".into(),
                ));
            }
            Ok(())
        };
        if expected == next {
            return check();
        }
        let Some(text) = next else {
            check()?;
            fs::remove_file(&self.path)?;
            return Ok(());
        };
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = self
            .path
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        let result = (|| -> Result<()> {
            file.write_all(text.as_bytes())?;
            if expected.is_some() {
                file.set_permissions(fs::metadata(&self.path)?.permissions())?;
            }
            file.sync_all()?;
            drop(file);
            check()?;
            fs::rename(&temp, &self.path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

pub(super) fn commit(changes: Vec<Change>) -> Result<()> {
    for (index, change) in changes.iter().enumerate() {
        if let Err(error) = change.replace(change.before.as_deref(), change.after.as_deref()) {
            for applied in changes[..index].iter().rev() {
                if applied.before != applied.after {
                    applied
                        .replace(applied.after.as_deref(), applied.before.as_deref())
                        .map_err(|rollback| {
                            Error::Config(format!(
                                "{error}; Cursor settings rollback failed: {rollback}"
                            ))
                        })?;
                }
            }
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_change_to_second_file_rolls_back_first_and_receipt() {
        let root = tempfile::tempdir().unwrap();
        let receipt = root.path().join("owner");
        let desktop = root.path().join("desktop");
        let machine = root.path().join("machine");
        fs::write(&desktop, "// original\n{}\n").unwrap();
        let changes = [&receipt, &desktop, &machine]
            .into_iter()
            .map(|path| {
                let mut change = Change::load(path.clone()).unwrap();
                change.after = Some("applied".into());
                change
            })
            .collect();
        fs::write(&machine, "concurrent edit").unwrap();
        assert!(commit(changes).is_err());
        assert_eq!(fs::read_to_string(desktop).unwrap(), "// original\n{}\n");
        assert_eq!(fs::read_to_string(machine).unwrap(), "concurrent edit");
        assert!(!receipt.exists());
    }
}
