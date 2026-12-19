use std::path::Path;

#[cfg(unix)]
use std::{
    fs::{File, Metadata},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Component,
};

#[cfg(unix)]
use rustix::{
    fs::{open, openat, statat, unlinkat, AtFlags, FileType, Mode, OFlags},
    io::Errno,
    process::geteuid,
};

use crate::{Error, Result};

#[cfg(unix)]
const MAX_BYTES: u64 = 64 * 1024;

#[cfg(unix)]
fn unavailable() -> Error {
    Error::Config("private credential mount unavailable".into())
}

#[cfg(unix)]
fn directory(root: &Path, id: &str) -> Result<File> {
    if id.len() != 36 || !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
        return Err(Error::Config("invalid credential reference".into()));
    }
    if !root.is_absolute()
        || root.file_name().is_none()
        || root.components().any(|part| part == Component::ParentDir)
    {
        return Err(Error::Config("invalid credential mount directory".into()));
    }

    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let directory = File::from(
        open(
            root.components().as_path(),
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .map_err(|_| unavailable())?,
    );
    let metadata = directory.metadata().map_err(|_| unavailable())?;
    if !metadata.is_dir()
        || metadata.uid() != geteuid().as_raw()
        || !matches!(metadata.mode() & 0o7777, 0o500 | 0o700)
    {
        return Err(unavailable());
    }
    Ok(directory)
}

#[cfg(unix)]
fn check_value(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() as u64 > MAX_BYTES
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(Error::Config("invalid mounted credential format".into()));
    }
    Ok(())
}

#[cfg(unix)]
fn read_from(directory: &File, id: &str) -> Result<(String, Metadata)> {
    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let file = File::from(openat(directory, id, flags, Mode::empty()).map_err(|_| unavailable())?);
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file()
        || metadata.uid() != geteuid().as_raw()
        || metadata.nlink() != 1
        || !matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
        || !(1..=MAX_BYTES).contains(&metadata.len())
    {
        return Err(unavailable());
    }

    let mut value = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut value)
        .map_err(|_| unavailable())?;
    if value.len() as u64 != metadata.len() {
        return Err(unavailable());
    }
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    check_value(&value)?;
    Ok((value, metadata))
}

#[cfg(unix)]
pub(super) fn read(root: &Path, id: &str) -> Result<String> {
    read_from(&directory(root, id)?, id).map(|(value, _)| value)
}

#[cfg(unix)]
pub(super) fn create(root: &Path, id: &str, value: &str) -> Result<()> {
    check_value(value)?;
    let directory = directory(root, id)?;
    if directory.metadata().map_err(|_| unavailable())?.mode() & 0o200 == 0 {
        return Err(unavailable());
    }
    let flags = OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::CREATE | OFlags::EXCL;
    let mut file = File::from(
        openat(&directory, id, flags, Mode::RUSR | Mode::WUSR).map_err(|_| unavailable())?,
    );
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file()
        || metadata.uid() != geteuid().as_raw()
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o600
    {
        return Err(unavailable());
    }
    file.write_all(value.as_bytes())
        .map_err(|_| unavailable())?;
    file.sync_all().map_err(|_| unavailable())?;
    directory.sync_all().map_err(|_| unavailable())?;
    let (stored, verified) = read_from(&directory, id)?;
    if verified.dev() != metadata.dev()
        || verified.ino() != metadata.ino()
        || verified.len() != value.len() as u64
        || stored != value
    {
        return Err(unavailable());
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn delete(root: &Path, id: &str) -> Result<()> {
    let directory = directory(root, id)?;
    if directory.metadata().map_err(|_| unavailable())?.mode() & 0o200 == 0 {
        return Err(unavailable());
    }
    let stat = match statat(&directory, id, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(()),
        Err(_) => return Err(unavailable()),
    };
    if FileType::from_raw_mode(stat.st_mode as _) != FileType::RegularFile
        || stat.st_uid != geteuid().as_raw()
        || stat.st_nlink != 1
    {
        return Err(unavailable());
    }
    match unlinkat(&directory, id, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {
            let _ = directory.sync_all();
            Ok(())
        }
        Err(_) => Err(unavailable()),
    }
}

#[cfg(not(unix))]
pub(super) fn read(_root: &Path, _id: &str) -> Result<String> {
    Err(Error::Config(
        "credential mounts are unavailable on this platform".into(),
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{symlink, PermissionsExt},
        path::Path,
    };

    use super::{create, read, MAX_BYTES};

    const ID: &str = "980ee905-eb19-4036-bb21-b618a17cc9b7";

    fn private_mount() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), Permissions::from_mode(0o700)).unwrap();
        directory
    }

    fn write_sample(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
    }

    fn rejected(root: &Path, id: &str) {
        let error = read(root, id).unwrap_err().to_string();
        assert!(!error.contains(root.to_string_lossy().as_ref()));
        assert!(!error.contains(ID));
        assert!(!error.contains("sample"));
    }

    #[test]
    fn creates_once_with_private_mode_and_verifies_the_exact_bytes() {
        let mount = private_mount();
        let root = mount.path();
        create(root, ID, "first sample").unwrap();
        let file = root.join(ID);
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        assert_eq!(fs::read(&file).unwrap(), b"first sample");
        assert_eq!(read(root, ID).unwrap(), "first sample");
        for value in ["first sample", "other sample"] {
            let error = create(root, ID, value).unwrap_err().to_string();
            assert!(!error.contains("sample"));
            assert!(!error.contains(ID));
            assert!(!error.contains(root.to_string_lossy().as_ref()));
            assert_eq!(fs::read(&file).unwrap(), b"first sample");
        }
    }

    #[test]
    fn concurrent_creators_cannot_replace_the_winning_file() {
        let mount = private_mount();
        let root = mount.path();
        let ready = std::sync::Barrier::new(2);
        let create_once = |value| {
            ready.wait();
            create(root, ID, value).is_ok()
        };
        std::thread::scope(|scope| {
            let left = scope.spawn(|| create_once("first sample"));
            let right = create_once("second sample");
            assert_ne!(left.join().unwrap(), right);
            let expected = if right {
                "second sample"
            } else {
                "first sample"
            };
            assert_eq!(read(root, ID).unwrap(), expected);
        });
    }

    #[test]
    fn rejects_invalid_create_inputs_before_creating_a_file_or_directory() {
        let mount = private_mount();
        let root = mount.path();
        let missing = root.join("missing");
        assert!(create(&missing, ID, "sample").is_err());
        assert!(!missing.exists());
        for value in ["", "sample\n", " sample", "sample ", "sample\0"] {
            assert!(create(root, ID, value).is_err());
        }
        assert!(create(root, ID, &"a".repeat(MAX_BYTES as usize + 1)).is_err());
        assert!(create(root, &ID.to_uppercase(), "sample").is_err());
        for mode in [0o500, 0o710, 0o701] {
            fs::set_permissions(root, Permissions::from_mode(mode)).unwrap();
            assert!(create(root, ID, "sample").is_err());
        }
        fs::set_permissions(root, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn creation_never_follows_or_replaces_a_link() {
        let mount = private_mount();
        let root = mount.path();
        let alias = private_mount();
        let target = alias.path().join(ID);
        let linked_root = root.join("alias");
        symlink(alias.path(), &linked_root).unwrap();
        assert!(create(&linked_root, ID, "sample").is_err());
        symlink(&target, root.join(ID)).unwrap();
        assert!(create(root, ID, "sample").is_err());
        assert_eq!(fs::read_link(root.join(ID)).unwrap(), target);
        assert!(!target.exists());
    }

    #[test]
    fn reads_private_file_and_reopens_after_atomic_rotation() {
        let mount = private_mount();
        let root = mount.path();
        let file = root.join(ID);
        rejected(root, ID);
        assert!(!file.exists());
        write_sample(&file, b"first sample\n");
        assert_eq!(read(root, ID).unwrap(), "first sample");
        let replacement = root.join("replacement");
        write_sample(&replacement, "新样本\r\n".as_bytes());
        fs::set_permissions(&replacement, Permissions::from_mode(0o400)).unwrap();
        fs::rename(&replacement, &file).unwrap();
        fs::set_permissions(root, Permissions::from_mode(0o500)).unwrap();
        assert_eq!(read(root, ID).unwrap(), "新样本");
        assert_eq!(fs::read(&file).unwrap(), "新样本\r\n".as_bytes());
        fs::set_permissions(root, Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn refuses_other_reference_encodings_and_untrusted_paths() {
        let mount = private_mount();
        let root = mount.path();
        write_sample(&root.join(ID), b"sample");
        for id in [
            ID.to_uppercase(),
            ID.replace('-', ""),
            format!("{{{ID}}}"),
            format!("./{ID}"),
            format!("../{ID}"),
            root.join(ID).to_string_lossy().into_owned(),
        ] {
            rejected(root, &id);
        }
        rejected(Path::new("relative"), ID);
        rejected(&root.join("child/.."), ID);
        let wrapper = private_mount();
        let alias = wrapper.path().join("alias");
        symlink(root, &alias).unwrap();
        rejected(&alias, ID);
        rejected(&alias.join("."), ID);
        rejected(&alias.join(""), ID);
    }

    #[test]
    fn refuses_links_directories_and_exposed_permissions_without_repairing_them() {
        let mount = private_mount();
        let root = mount.path();
        let file = root.join(ID);
        write_sample(&file, b"sample");
        for mode in [0o640, 0o604, 0o700, 0o4600] {
            fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
            rejected(root, ID);
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
                mode
            );
        }
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        for mode in [0o750, 0o701] {
            fs::set_permissions(root, Permissions::from_mode(mode)).unwrap();
            rejected(root, ID);
        }
        fs::set_permissions(root, Permissions::from_mode(0o700)).unwrap();
        let alias = private_mount();
        symlink(&file, alias.path().join(ID)).unwrap();
        rejected(alias.path(), ID);
        fs::hard_link(&file, root.join("duplicate")).unwrap();
        rejected(root, ID);
        let not_file = private_mount();
        fs::create_dir(not_file.path().join(ID)).unwrap();
        rejected(not_file.path(), ID);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_a_fifo_without_waiting_for_a_writer() {
        let mount = private_mount();
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            mount.path().join(ID),
            rustix::fs::Mode::RUSR,
        )
        .unwrap();
        rejected(mount.path(), ID);
    }

    #[test]
    fn enforces_utf8_single_line_and_size_limits() {
        let mount = private_mount();
        let file = mount.path().join(ID);
        for bytes in [
            b"".as_slice(),
            b"\xff",
            b"\r\n",
            b"  ",
            b" sample",
            b"sample \n",
            b"sample\r",
            b"sample\n\n",
            b"sam\nple",
            b"sam\0ple",
            b"sam\tple",
            "sam\u{0085}ple".as_bytes(),
        ] {
            write_sample(&file, bytes);
            rejected(mount.path(), ID);
        }
        write_sample(&file, &vec![b'a'; MAX_BYTES as usize]);
        assert_eq!(read(mount.path(), ID).unwrap().len() as u64, MAX_BYTES);
        write_sample(&file, &vec![b'a'; MAX_BYTES as usize + 1]);
        rejected(mount.path(), ID);
    }

    #[test]
    fn delete_unlinks_private_file_idempotently_and_refuses_links_or_readonly_mounts() {
        let mount = private_mount();
        let root = mount.path();
        super::delete(root, ID).unwrap();
        create(root, ID, "sample").unwrap();
        assert!(root.join(ID).exists());
        super::delete(root, ID).unwrap();
        assert!(!root.join(ID).exists());
        super::delete(root, ID).unwrap();

        create(root, ID, "sample").unwrap();
        fs::set_permissions(root, Permissions::from_mode(0o500)).unwrap();
        assert!(super::delete(root, ID).is_err());
        fs::set_permissions(root, Permissions::from_mode(0o700)).unwrap();
        super::delete(root, ID).unwrap();

        let alias = private_mount();
        let target = alias.path().join(ID);
        write_sample(&target, b"sample");
        symlink(&target, root.join(ID)).unwrap();
        assert!(super::delete(root, ID).is_err());
        assert!(target.exists());
    }
}
