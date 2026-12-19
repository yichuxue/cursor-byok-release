use std::{
    borrow::Cow,
    ffi::OsStr,
    io,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Mutex,
    time::{timeout, timeout_at, Instant},
};

use crate::{Error, Result};

const MAX_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
static CREATION: Mutex<()> = Mutex::const_new(());

struct SecretTool<'a> {
    program: Cow<'a, Path>,
    deadline: Duration,
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Lookup,
    Store(&'a str),
    Clear,
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn resolve_program_from(preferred: &Path, path_env: Option<&OsStr>) -> PathBuf {
    if is_executable_file(preferred) {
        return preferred.to_path_buf();
    }
    if let Some(paths) = path_env {
        for directory in std::env::split_paths(paths) {
            if !directory.is_absolute()
                || directory
                    .components()
                    .any(|component| component == Component::ParentDir)
            {
                continue;
            }
            let candidate = directory.join("secret-tool");
            if is_executable_file(&candidate) {
                return candidate;
            }
        }
    }
    preferred.to_path_buf()
}

#[cfg(target_os = "linux")]
fn system() -> SecretTool<'static> {
    SecretTool {
        #[cfg(not(test))]
        program: Cow::Owned(resolve_program_from(
            Path::new("/usr/bin/secret-tool"),
            std::env::var_os("PATH").as_deref(),
        )),
        #[cfg(test)]
        program: Cow::Borrowed(Path::new("")),
        deadline: Duration::from_secs(30),
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn read(id: &str) -> Result<String> {
    system().read(id).await
}

#[cfg(target_os = "linux")]
pub(super) async fn create(id: &str, value: &str) -> Result<()> {
    system().create(id, value).await
}

#[cfg(target_os = "linux")]
pub(super) async fn delete(id: &str) -> Result<()> {
    system().delete(id).await
}

fn unavailable() -> Error {
    Error::Config("Linux Secret Service unavailable or locked".into())
}

fn valid(value: &str) -> bool {
    (1..=MAX_BYTES).contains(&value.len())
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

impl SecretTool<'_> {
    async fn read(&self, id: &str) -> Result<String> {
        self.invoke(id, Action::Lookup, Instant::now() + self.deadline)
            .await?
            .ok_or_else(|| Error::Config("Linux credential not found".into()))
    }

    async fn create(&self, id: &str, value: &str) -> Result<()> {
        if !valid(value) {
            return Err(Error::Config("invalid Linux credential format".into()));
        }
        let end = Instant::now() + self.deadline;
        let _guard = timeout_at(end, CREATION.lock())
            .await
            .map_err(|_| unavailable())?;
        if let Some(existing) = self.invoke(id, Action::Lookup, end).await? {
            return if existing == value {
                Ok(())
            } else {
                Err(Error::Config("Linux credential reference conflict".into()))
            };
        }
        self.invoke(id, Action::Store(value), end).await?;
        if self.invoke(id, Action::Lookup, end).await?.as_deref() != Some(value) {
            return Err(Error::Config("Linux credential verification failed".into()));
        }
        Ok(())
    }

    async fn delete(&self, id: &str) -> Result<()> {
        let end = Instant::now() + self.deadline;
        let _guard = timeout_at(end, CREATION.lock())
            .await
            .map_err(|_| unavailable())?;
        self.invoke(id, Action::Clear, end).await?;
        Ok(())
    }

    async fn invoke(&self, id: &str, action: Action<'_>, end: Instant) -> Result<Option<String>> {
        if Instant::now() >= end {
            return Err(unavailable());
        }
        let mut command = Command::new(self.program.as_ref());
        command.env_clear();
        #[cfg(not(test))]
        for name in [
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "HOME",
            "LANG",
            "LC_ALL",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        match action {
            Action::Store(_) => {
                command
                    .args(["store", "--label=Cursor BYOK"])
                    .stdin(Stdio::piped());
            }
            Action::Lookup => {
                command.arg("lookup").stdin(Stdio::null());
            }
            Action::Clear => {
                command.arg("clear").stdin(Stdio::null());
            }
        }
        let mut child = command
            .args(["service", "Cursor BYOK", "account", id])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| unavailable())?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(unavailable)?;
        let mut stderr = child.stderr.take().ok_or_else(unavailable)?;
        let input = match action {
            Action::Store(value) => Some(value),
            Action::Lookup | Action::Clear => None,
        };
        let write = async move {
            if let Some(value) = input {
                let mut pipe = stdin.ok_or(io::ErrorKind::BrokenPipe)?;
                pipe.write_all(value.as_bytes()).await?;
            }
            Ok::<_, io::Error>(())
        };
        let output = async move {
            let mut bytes = Vec::new();
            stdout
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await?;
            if bytes.len() > MAX_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok::<_, io::Error>(bytes)
        };
        let diagnostics = async move {
            let mut total = 0usize;
            let mut buffer = [0u8; 1024];
            loop {
                let read = stderr.read(&mut buffer).await?;
                if read == 0 {
                    break;
                }
                total = total.saturating_add(read);
                if total > MAX_STDERR_BYTES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            Ok::<_, io::Error>(total)
        };
        let run = async { tokio::try_join!(child.wait(), write, output, diagnostics) };
        let Ok(Ok((status, (), bytes, stderr_bytes))) = timeout_at(end, run).await else {
            if child.id().is_some() {
                let _ = timeout(Duration::from_secs(1), child.kill()).await;
            }
            return Err(unavailable());
        };
        if stderr_bytes > 0 {
            tracing::warn!(
                exit_code = status.code(),
                stderr_bytes,
                "Linux secret-tool wrote diagnostic output to stderr"
            );
        }
        match (action, status.code()) {
            (Action::Lookup, Some(1)) if bytes.is_empty() && stderr_bytes == 0 => Ok(None),
            (Action::Store(_) | Action::Clear, Some(0)) if bytes.is_empty() => Ok(None),
            (Action::Lookup, Some(0)) => String::from_utf8(bytes)
                .ok()
                .filter(|value| valid(value))
                .map(Some)
                .ok_or_else(unavailable),
            _ => Err(unavailable()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    use super::*;

    const ID: &str = "83146b2e-f6da-4ffb-aa0b-ab60f170bbbc";

    fn fake(script: &str) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("fake-service");
        fs::write(&program, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        (directory, program)
    }

    fn tool(program: &Path) -> SecretTool<'_> {
        SecretTool {
            program: Cow::Borrowed(program),
            deadline: Duration::from_secs(5),
        }
    }

    #[tokio::test]
    async fn uses_only_anonymous_pipes_and_does_not_rewrite_existing_entries() {
        let (_directory, program) = fake(
            r#"
action=$1
shift
if [ "$action" = store ]; then
    [ "$1" = '--label=Cursor BYOK' ] || exit 2
    shift
fi
[ "$#" -eq 4 ] && [ "$1" = service ] && [ "$2" = 'Cursor BYOK' ] &&
    [ "$3" = account ] && [ "$4" = 83146b2e-f6da-4ffb-aa0b-ab60f170bbbc ] || exit 2
case "$action" in
    lookup)
        [ -e "$0.created" ] || exit 1
        printf '%s%s' sam ple
        ;;
    store)
        [ ! -e "$0.created" ] || exit 2
        if IFS= read -r data; then exit 2; fi
        [ "$data" = "sam"'ple' ] || exit 2
        : > "$0.created"
        ;;
    *) exit 2 ;;
esac"#,
        );
        let tool = tool(&program);
        assert!(tool.read(ID).await.is_err());
        let (first, second) = tokio::join!(tool.create(ID, "sample"), tool.create(ID, "sample"));
        first.unwrap();
        second.unwrap();
        assert!(tool.create(ID, "different").await.is_err());
        assert!(tool.read(ID).await.unwrap() == "sample");
    }

    #[tokio::test]
    async fn failures_do_not_expose_output_or_attempt_a_store() {
        for result in [
            "printf 'diagnostic' >&2; exit 1",
            "printf 'diagnostic'; exit 1",
            "exit 2",
            "exit 0",
            "printf '\\377'",
            "printf 'line\\n'",
            "printf 'multiple\\nlines'",
            "printf '%065537d' 1",
        ] {
            let (directory, program) = fake(&format!(
                "if [ \"$1\" = store ]; then : > \"$0.unexpected\"; exit 2; fi\n{result}"
            ));
            let error = tool(&program)
                .create(ID, "sample")
                .await
                .unwrap_err()
                .to_string();
            for private in [
                ID,
                "sample",
                "diagnostic",
                directory.path().to_str().unwrap(),
            ] {
                assert!(!error.contains(private));
            }
            assert!(!program.with_extension("unexpected").exists());
        }
    }

    #[tokio::test]
    async fn mismatched_readback_aborts_creation() {
        let (_directory, program) = fake(
            r#"
if [ "$1" = store ]; then
    IFS= read -r data || :
    : > "$0.created"
elif [ -e "$0.created" ]; then
    printf 'unexpected'
else
    exit 1
fi"#,
        );
        let error = tool(&program).create(ID, "sample").await.unwrap_err();
        assert!(matches!(error, Error::Config(message) if message.contains("verification")));
    }

    #[tokio::test]
    async fn rejects_invalid_input_and_allows_exactly_the_maximum_output() {
        let (_directory, program) = fake("printf '%065536d' 1");
        let helper = tool(&program);
        assert_eq!(helper.read(ID).await.unwrap().len(), MAX_BYTES);
        let too_long = "x".repeat(MAX_BYTES + 1);
        for invalid in ["", " x", "x\n", "x\0y", &too_long] {
            let error = helper.create(ID, invalid).await.unwrap_err();
            assert!(matches!(error, Error::Config(message) if message.contains("format")));
        }
    }

    #[tokio::test]
    async fn missing_service_and_stalled_helpers_fail_closed() {
        let (_directory, program) = fake("exec /bin/sleep 30");
        assert!(tool(&program.with_extension("absent"))
            .read(ID)
            .await
            .is_err());
        let stalled = SecretTool {
            program: Cow::Borrowed(&program),
            deadline: Duration::from_millis(100),
        };
        let result = timeout(Duration::from_secs(3), stalled.read(ID))
            .await
            .unwrap();
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn clears_entries_and_tolerates_stderr_warnings_on_zero_exit() {
        let (_directory, program) = fake(
            r#"
action=$1
shift
if [ "$action" = store ]; then
    shift
fi
printf 'libsecret-WARNING **: benign desktop stderr warning\n' >&2
case "$action" in
    lookup)
        [ -e "$0.created" ] || exit 1
        printf 'sample'
        ;;
    store)
        IFS= read -r data || :
        : > "$0.created"
        ;;
    clear)
        rm -f "$0.created"
        ;;
    *) exit 2 ;;
esac"#,
        );
        let helper = tool(&program);
        // When lookup exits 1 with stderr diagnostics, it must still fail closed rather than look missing.
        assert!(helper.read(ID).await.is_err());
        // Create directly via a helper that writes stderr only on success (exit 0).
        let (_directory2, clean_program) = fake(
            r#"
action=$1
shift
if [ "$action" = store ]; then
    shift
fi
case "$action" in
    lookup)
        [ -e "$0.created" ] || exit 1
        printf 'libsecret-WARNING **: benign lookup warning\n' >&2
        printf 'sample'
        ;;
    store)
        IFS= read -r data || :
        printf 'libsecret-WARNING **: benign store warning\n' >&2
        : > "$0.created"
        ;;
    clear)
        printf 'libsecret-WARNING **: benign clear warning\n' >&2
        rm -f "$0.created"
        ;;
    *) exit 2 ;;
esac"#,
        );
        let helper = tool(&clean_program);
        helper.create(ID, "sample").await.unwrap();
        assert_eq!(helper.read(ID).await.unwrap(), "sample");
        helper.delete(ID).await.unwrap();
        assert!(helper.read(ID).await.is_err());
    }

    #[test]
    fn resolves_preferred_secret_tool_or_safe_path_entry() {
        let directory = tempfile::tempdir().unwrap();
        let preferred_dir = directory.path().join("usr-bin");
        let path_dir = directory.path().join("local-bin");
        fs::create_dir(&preferred_dir).unwrap();
        fs::create_dir(&path_dir).unwrap();
        let preferred = preferred_dir.join("secret-tool");
        let fallback = path_dir.join("secret-tool");
        fs::write(&fallback, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o755)).unwrap();

        let relative_and_valid = std::env::join_paths([
            Path::new("relative/bin"),
            &path_dir.join("child/.."),
            &path_dir,
        ])
        .unwrap();
        assert_eq!(
            resolve_program_from(&preferred, Some(relative_and_valid.as_os_str())),
            fallback
        );

        fs::write(&preferred, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&preferred, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            resolve_program_from(&preferred, Some(relative_and_valid.as_os_str())),
            preferred
        );
    }
}
