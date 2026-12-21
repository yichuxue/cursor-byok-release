//! Managed `grokk` launcher for routing the native `grok` CLI through this
//! app's local MITM proxy and HTTP/1.1 local loop without modifying `grok` itself.
//!
//! - macOS / Linux: installs executable `<data_dir>/cli/bin/grokk` and adds
//!   `<data_dir>/cli/bin` to the user's shell rc `PATH` via a signed block.
//! - Windows: installs `<data_dir>\cli\bin\grokk.cmd` (CMD + PowerShell) and
//!   `<data_dir>\cli\bin\grokk` (Git Bash), and registers `<data_dir>\cli\bin`
//!   in `HKCU\Environment\Path` with `WM_SETTINGCHANGE`.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use nsh_core::prelude::JsObject;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::{Error, Result, account, proxy};

/// Optional BYOK model overrides for Grok CLI daemon-route side-calls.
///
/// On Grok CLI's daemon (`local-loop`) route, `xai-grok-agent-host` omits
/// `requestedModel` on session-title, title-refresh, turn-summary,
/// conversation-recap, and prompt-suggestion calls, falling back to the
/// session's main model. Subscribing to this value from `InferenceService`
/// routes those side-calls to the user's chosen models without requiring a
/// `grokk` restart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokSideCallModels {
    /// Model for session titles, title refresh, turn summaries, and conversation recaps.
    pub session_summary: Option<String>,
    /// Optional reasoning effort override for session titles and summaries.
    pub session_summary_reasoning_effort: Option<String>,
    /// Model for next-prompt ghost text suggestions.
    pub prompt_suggestions: Option<String>,
    /// Optional reasoning effort override for prompt suggestions.
    pub prompt_suggestions_reasoning_effort: Option<String>,
}

const BLOCK_START: &str = "# >>> cursor-byok grokk >>>";
const BLOCK_END: &str = "# <<< cursor-byok grokk <<<";
const REASONING_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

const fn default_true() -> bool {
    true
}

fn normalize_optional_model(model: Option<String>) -> Option<String> {
    model
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

fn normalize_optional_effort(effort: Option<String>) -> Option<String> {
    let effort = effort?.trim().to_ascii_lowercase();
    REASONING_EFFORTS
        .contains(&effort.as_str())
        .then_some(effort)
}

/// User-configured auxiliary call policy injected by the managed `grokk` launcher.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent Grok CLI feature toggles persisted 1:1 as JSON booleans"
)]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsObject)]
#[serde(rename_all = "camelCase")]
pub struct GrokCliSettings {
    /// Whether Grok TUI predicts the next user prompt after each turn (`GROK_PROMPT_SUGGESTIONS`).
    #[serde(default = "default_true")]
    pub prompt_suggestions: bool,
    /// Optional BYOK model id (`custom:<provider>/<model>`) for prompt suggestions
    /// (`GROK_PROMPT_SUGGESTIONS_MODEL`). `None` follows the session model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_suggestions_model: Option<String>,
    /// Optional reasoning effort override (`low`/`medium`/`high`/`xhigh`/`max`)
    /// for prompt suggestions. `None` uses the model's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_suggestions_reasoning_effort: Option<String>,
    /// Whether Grok generates a short summary after each turn (`GROK_TURN_SUMMARY`).
    #[serde(default = "default_true")]
    pub turn_summary: bool,
    /// Whether Grok refreshes the session title after early turns (`GROK_TITLE_REFRESH`).
    #[serde(default = "default_true")]
    pub title_refresh: bool,
    /// Whether Grok generates a session recap when resuming (`GROK_SESSION_RECAP`).
    #[serde(default = "default_true")]
    pub session_recap: bool,
    /// Optional BYOK model id (`custom:<provider>/<model>`) for session titles and summaries
    /// (`GROK_SESSION_SUMMARY_MODEL`). `None` follows the session model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_summary_model: Option<String>,
    /// Optional reasoning effort override (`low`/`medium`/`high`/`xhigh`/`max`)
    /// for session titles and summaries. `None` uses the model's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_summary_reasoning_effort: Option<String>,
}

impl Default for GrokCliSettings {
    fn default() -> Self {
        Self {
            prompt_suggestions: true,
            prompt_suggestions_model: None,
            prompt_suggestions_reasoning_effort: None,
            turn_summary: true,
            title_refresh: true,
            session_recap: true,
            session_summary_model: None,
            session_summary_reasoning_effort: None,
        }
    }
}

impl GrokCliSettings {
    pub(crate) fn normalize(mut self) -> Self {
        self.prompt_suggestions_model = normalize_optional_model(self.prompt_suggestions_model);
        self.prompt_suggestions_reasoning_effort = self
            .prompt_suggestions_model
            .as_ref()
            .and_then(|_| normalize_optional_effort(self.prompt_suggestions_reasoning_effort));
        self.session_summary_model = normalize_optional_model(self.session_summary_model);
        self.session_summary_reasoning_effort = self
            .session_summary_model
            .as_ref()
            .and_then(|_| normalize_optional_effort(self.session_summary_reasoning_effort));
        self
    }

    fn side_call_models(&self) -> GrokSideCallModels {
        GrokSideCallModels {
            session_summary: self.session_summary_model.clone(),
            session_summary_reasoning_effort: self.session_summary_reasoning_effort.clone(),
            prompt_suggestions: self.prompt_suggestions_model.clone(),
            prompt_suggestions_reasoning_effort: self.prompt_suggestions_reasoning_effort.clone(),
        }
    }

    fn env_overrides(&self) -> Vec<(&'static str, String)> {
        let mut envs = Vec::new();
        if !self.prompt_suggestions {
            envs.push(("GROK_PROMPT_SUGGESTIONS", "0".to_owned()));
        } else if let Some(model) = &self.prompt_suggestions_model {
            envs.push(("GROK_PROMPT_SUGGESTIONS_MODEL", model.clone()));
        }
        if !self.turn_summary {
            envs.push(("GROK_TURN_SUMMARY", "0".to_owned()));
        }
        if !self.title_refresh {
            envs.push(("GROK_TITLE_REFRESH", "0".to_owned()));
        }
        if !self.session_recap {
            envs.push(("GROK_SESSION_RECAP", "0".to_owned()));
        }
        if let Some(model) = &self.session_summary_model {
            envs.push(("GROK_SESSION_SUMMARY_MODEL", model.clone()));
        }
        envs
    }
}

/// How `<data_dir>/cli/bin` is registered onto `PATH`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PathTarget {
    /// macOS / Linux: add a signed `export PATH=...` block to the shell rc file.
    ShellRc(PathBuf),
    /// Windows: register the directory in `HKCU\Environment\Path`.
    WindowsUserPath,
    /// Unsupported platform: only copyable one-shot command is offered.
    Unsupported,
}

/// Snapshot of native `grok` CLI integration reported to the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokCliStatus {
    /// Whether this platform supports installing the managed `grokk` launcher.
    pub supported: bool,
    /// Whether both the launcher script(s) and the `PATH` registration are in place.
    pub installed: bool,
    /// Where `PATH` is configured (e.g. `~/.zshrc` or `HKCU\Environment\Path`).
    pub rc_path: Option<String>,
    /// Copyable command: activate command when installed, or a one-shot run command.
    pub command: String,
    /// Whether `~/.grok/config.toml` configures a direct `base_url` override that
    /// bypasses the local proxy via `privateInference`.
    pub direct_override: bool,
    /// Auxiliary call switches and model overrides injected by `grokk`.
    pub settings: GrokCliSettings,
}

/// Manages the `grokk` launcher scripts, `PATH` registration, and `config.toml` probe.
fn side_call_models_channel() -> &'static watch::Sender<GrokSideCallModels> {
    static CHANNEL: OnceLock<watch::Sender<GrokSideCallModels>> = OnceLock::new();
    CHANNEL.get_or_init(|| {
        let initial = crate::storage::data_dir()
            .ok()
            .map(|dir| load_settings_from(&dir.join("grok_cli.json")).side_call_models())
            .unwrap_or_default();
        let (tx, _rx) = watch::channel(initial);
        tx
    })
}

/// Live subscription to the user's configured Grok CLI side-call model overrides.
pub fn subscribe_grok_side_call_models() -> watch::Receiver<GrokSideCallModels> {
    side_call_models_channel().subscribe()
}

fn load_settings_from(path: &Path) -> GrokCliSettings {
    match fs::read_to_string(path) {
        Ok(data) => match serde_json::from_str::<GrokCliSettings>(&data) {
            Ok(settings) => settings.normalize(),
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "grok_cli.json is not valid JSON; using default Grok CLI settings"
                );
                GrokCliSettings::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => GrokCliSettings::default(),
        Err(error) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "cannot read grok_cli.json; using default Grok CLI settings"
            );
            GrokCliSettings::default()
        }
    }
}

#[derive(Clone, Debug)]
pub struct GrokCliStore {
    data_dir: PathBuf,
    target: PathTarget,
    grok_config: PathBuf,
    publish_live: bool,
}

impl GrokCliStore {
    /// Production paths under `data_dir`, the platform `PATH` target, and `~/.grok/config.toml`.
    pub fn managed(data_dir: PathBuf) -> Result<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Config("cannot resolve the user home directory".into()))?;
        Ok(Self {
            data_dir,
            target: default_path_target(&home),
            grok_config: home.join(".grok").join("config.toml"),
            publish_live: true,
        })
    }

    /// Explicit POSIX shell rc paths for unit tests, never touching the user's home directory.
    #[cfg(test)]
    pub(super) fn at(data_dir: PathBuf, rc_path: Option<PathBuf>, grok_config: PathBuf) -> Self {
        Self {
            data_dir,
            target: rc_path.map_or(PathTarget::Unsupported, PathTarget::ShellRc),
            grok_config,
            publish_live: false,
        }
    }

    fn bin_dir(&self) -> PathBuf {
        self.data_dir.join("cli").join("bin")
    }

    fn posix_launcher(&self) -> PathBuf {
        self.bin_dir().join("grokk")
    }

    fn cmd_launcher(&self) -> PathBuf {
        self.bin_dir().join("grokk.cmd")
    }

    fn ca_cert_path(&self) -> PathBuf {
        self.data_dir.join("ca").join("ca.crt")
    }

    fn settings_path(&self) -> PathBuf {
        self.data_dir.join("grok_cli.json")
    }

    fn load_settings(&self) -> GrokCliSettings {
        load_settings_from(&self.settings_path())
    }

    /// Probes the current `grokk` launcher state without returning errors.
    #[must_use]
    pub fn status(&self, proxy_url: Option<&str>) -> GrokCliStatus {
        let supported = !matches!(self.target, PathTarget::Unsupported);
        let installed = self.is_installed();
        let settings = self.load_settings();
        let command = if installed {
            self.activate_command()
        } else {
            self.one_shot_command(proxy_url, &settings)
        };
        let rc_path = match &self.target {
            PathTarget::ShellRc(path) => Some(display_path(path)),
            PathTarget::WindowsUserPath => Some("HKCU\\Environment\\Path".to_owned()),
            PathTarget::Unsupported => None,
        };
        GrokCliStatus {
            supported,
            installed,
            rc_path,
            command,
            direct_override: has_direct_base_url(&self.grok_config),
            settings,
        }
    }

    /// Installs or removes the managed `grokk` launcher and `PATH` entry.
    pub fn set_installed(&self, intent: super::TakeoverIntent) -> Result<()> {
        match intent {
            super::TakeoverIntent::Enabled => self.install(),
            super::TakeoverIntent::Disabled => self.uninstall(),
        }
    }

    /// Persists the auxiliary call settings and refreshes any installed `grokk` launcher script.
    pub fn set_settings(&self, settings: GrokCliSettings) -> Result<()> {
        let normalized = settings.normalize();
        let json = serde_json::to_string_pretty(&normalized).map_err(|error| {
            Error::Config(format!("failed to serialize grok CLI settings: {error}"))
        })?;
        write_atomic(&self.settings_path(), &json)?;
        if self.publish_live {
            side_call_models_channel().send_replace(normalized.side_call_models());
        }
        if self.is_installed() {
            self.write_launchers(&normalized)?;
        }
        Ok(())
    }

    fn is_installed(&self) -> bool {
        match &self.target {
            PathTarget::ShellRc(rc_path) => {
                self.posix_launcher().is_file()
                    && fs::read_to_string(rc_path)
                        .is_ok_and(|contents| has_managed_block(&contents))
            }
            PathTarget::WindowsUserPath => {
                self.cmd_launcher().is_file()
                    && self.posix_launcher().is_file()
                    && windows_user_path_contains(&self.bin_dir())
            }
            PathTarget::Unsupported => false,
        }
    }

    fn write_launchers(&self, settings: &GrokCliSettings) -> Result<()> {
        let token = account::local_token()?;
        let posix_script = render_posix_launcher(&self.data_dir, &token, settings);
        write_atomic(&self.posix_launcher(), &posix_script)?;
        set_executable(&self.posix_launcher())?;
        if matches!(self.target, PathTarget::WindowsUserPath) {
            let cmd_script = render_windows_cmd_launcher(&self.data_dir, &token, settings);
            write_atomic(&self.cmd_launcher(), &cmd_script)?;
        }
        Ok(())
    }

    fn install(&self) -> Result<()> {
        if matches!(self.target, PathTarget::Unsupported) {
            return Err(Error::Config(
                "automatic grokk installation is not supported on this platform".into(),
            ));
        }
        let settings = self.load_settings();
        self.write_launchers(&settings)?;

        match &self.target {
            PathTarget::ShellRc(rc_path) => {
                let existing = match fs::read_to_string(rc_path) {
                    Ok(content) => content,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                    Err(error) => return Err(error.into()),
                };
                let block = render_posix_rc_block(&self.bin_dir());
                let updated = upsert_managed_block(&existing, &block);
                write_atomic(rc_path, &updated)?;
                tracing::info!(rc = %rc_path.display(), "installed managed grokk launcher");
            }
            PathTarget::WindowsUserPath => {
                ensure_windows_user_path(&self.bin_dir())?;
                tracing::info!(dir = %self.bin_dir().display(), "installed managed grokk launcher");
            }
            PathTarget::Unsupported => {}
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<()> {
        match &self.target {
            PathTarget::ShellRc(rc_path) => match fs::read_to_string(rc_path) {
                Ok(existing) => {
                    if let Some(cleaned) = remove_managed_block(&existing) {
                        write_atomic(rc_path, &cleaned)?;
                        tracing::info!(rc = %rc_path.display(), "removed managed grokk PATH block");
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            PathTarget::WindowsUserPath => {
                remove_windows_user_path(&self.bin_dir())?;
                tracing::info!(dir = %self.bin_dir().display(), "removed managed grokk PATH entry");
            }
            PathTarget::Unsupported => {}
        }
        for path in [self.posix_launcher(), self.cmd_launcher()] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn activate_command(&self) -> String {
        match self.target {
            PathTarget::WindowsUserPath => self.cmd_launcher().display().to_string(),
            PathTarget::ShellRc(_) | PathTarget::Unsupported => {
                format!("export PATH={}:\"$PATH\"", posix_quote(&self.bin_dir()))
            }
        }
    }

    fn one_shot_command(&self, proxy_url: Option<&str>, settings: &GrokCliSettings) -> String {
        let proxy = proxy_url.unwrap_or("http://127.0.0.1:<port>");
        let ca = self.ca_cert_path();
        let token = account::local_token().unwrap_or_default();
        let extra = settings.env_overrides();
        let loopback_no_proxy = proxy::REQUIRED_LOOPBACK_NO_PROXY.join(",");
        if matches!(self.target, PathTarget::WindowsUserPath) || cfg!(target_os = "windows") {
            let mut parts = vec![
                format!("$env:HTTPS_PROXY={}", ps_quote_str(proxy)),
                format!("$env:HTTP_PROXY={}", ps_quote_str(proxy)),
                "$env:ALL_PROXY=$null".to_owned(),
                format!("$env:NO_PROXY={}", ps_quote_str(&loopback_no_proxy)),
                "$env:NODE_USE_ENV_PROXY='1'".to_owned(),
                "$env:NODE_USE_SYSTEM_CA='1'".to_owned(),
                format!("$env:NODE_EXTRA_CA_CERTS={}", ps_quote(&ca)),
                "$env:GROK_HTTP_COMPATIBILITY='http1.1'".to_owned(),
                format!("$env:CURSOR_AUTH_TOKEN={}", ps_quote_str(&token)),
            ];
            for (key, value) in extra {
                parts.push(format!("$env:{key}={}", ps_quote_str(&value)));
            }
            parts.push("grok".to_owned());
            parts.join("; ")
        } else {
            let mut parts = vec![
                "env -u ALL_PROXY -u all_proxy".to_owned(),
                format!("HTTPS_PROXY={}", posix_quote_str(proxy)),
                format!("HTTP_PROXY={}", posix_quote_str(proxy)),
                format!("https_proxy={}", posix_quote_str(proxy)),
                format!("http_proxy={}", posix_quote_str(proxy)),
                format!("NO_PROXY={}", posix_quote_str(&loopback_no_proxy)),
                format!("no_proxy={}", posix_quote_str(&loopback_no_proxy)),
                "NODE_USE_ENV_PROXY=1".to_owned(),
                "NODE_USE_SYSTEM_CA=1".to_owned(),
                format!("NODE_EXTRA_CA_CERTS={}", posix_quote(&ca)),
                "GROK_HTTP_COMPATIBILITY=http1.1".to_owned(),
                format!("CURSOR_AUTH_TOKEN={}", posix_quote_str(&token)),
            ];
            for (key, value) in extra {
                parts.push(format!("{key}={}", posix_quote_str(&value)));
            }
            parts.push("grok".to_owned());
            parts.join(" ")
        }
    }
}

fn default_path_target(home: &Path) -> PathTarget {
    if cfg!(target_os = "windows") {
        return PathTarget::WindowsUserPath;
    }
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return PathTarget::Unsupported;
    }
    let shell = std::env::var("SHELL").unwrap_or_default();
    let name = Path::new(&shell)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let rc = match name {
        "zsh" => home.join(".zshrc"),
        "bash" => {
            let bashrc = home.join(".bashrc");
            let profile = home.join(".bash_profile");
            if cfg!(target_os = "macos") && !bashrc.exists() && profile.exists() {
                profile
            } else {
                bashrc
            }
        }
        _ if cfg!(target_os = "macos") => home.join(".zshrc"),
        _ => home.join(".profile"),
    };
    PathTarget::ShellRc(rc)
}

#[cfg(target_os = "windows")]
fn windows_user_path_contains(bin_dir: &Path) -> bool {
    super::windows::user_path_contains(&bin_dir.to_string_lossy())
}

#[cfg(not(target_os = "windows"))]
fn windows_user_path_contains(_bin_dir: &Path) -> bool {
    false
}

#[cfg(target_os = "windows")]
fn ensure_windows_user_path(bin_dir: &Path) -> Result<()> {
    super::windows::ensure_user_path_entry(&bin_dir.to_string_lossy())
}

#[cfg(not(target_os = "windows"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Windows implementation writes HKCU\\Environment\\Path and can fail"
)]
fn ensure_windows_user_path(_bin_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "windows")]
fn remove_windows_user_path(bin_dir: &Path) -> Result<()> {
    super::windows::remove_user_path_entry(&bin_dir.to_string_lossy())
}

#[cfg(not(target_os = "windows"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Windows implementation writes HKCU\\Environment\\Path and can fail"
)]
fn remove_windows_user_path(_bin_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Unix implementation updates file mode bits and can fail"
)]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn display_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(relative) = path.strip_prefix(&home)
    {
        return format!("~/{}", relative.display());
    }
    path.display().to_string()
}

fn posix_quote(path: &Path) -> String {
    posix_quote_str(&path.to_string_lossy())
}

fn posix_quote_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn ps_quote(path: &Path) -> String {
    ps_quote_str(&path.to_string_lossy())
}

fn ps_quote_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn render_posix_rc_block(bin_dir: &Path) -> String {
    let quoted = posix_quote(bin_dir);
    format!("{BLOCK_START}\nexport PATH={quoted}:\"$PATH\"\n{BLOCK_END}")
}

fn render_posix_launcher(data_dir: &Path, local_token: &str, settings: &GrokCliSettings) -> String {
    let dir = posix_quote(data_dir);
    let token = posix_quote_str(local_token);
    let mut extra_exports = String::new();
    for (key, value) in settings.env_overrides() {
        let quoted = posix_quote_str(&value);
        let _ = writeln!(
            extra_exports,
            "  if [ -z \"${{{key}:-}}\" ]; then export {key}={quoted}; fi"
        );
    }
    let no_proxy_snippet = proxy::POSIX_NO_PROXY_SNIPPET
        .lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"#!/bin/sh
# Managed by Cursor BYOK. Changes are overwritten when reinstalled.
_cbn_grok="$(command -v grok 2>/dev/null || true)"
if [ -z "$_cbn_grok" ] && [ -x "$HOME/.local/bin/grok" ]; then
  _cbn_grok="$HOME/.local/bin/grok"
elif [ -z "$_cbn_grok" ] && [ -x "$HOME/.grok/bin/grok" ]; then
  _cbn_grok="$HOME/.grok/bin/grok"
fi
if [ -z "$_cbn_grok" ]; then
  echo "grokk: could not find 'grok' in PATH, ~/.local/bin, or ~/.grok/bin" >&2
  exit 127
fi
_cbn_dir={dir}
_cbn_state="$_cbn_dir/harness.json"
_cbn_ca="$_cbn_dir/ca/ca.crt"
_cbn_port=""
if [ -f "$_cbn_state" ] && [ -f "$_cbn_ca" ]; then
  if sed -n 's/.*"enabled"[[:space:]]*:[[:space:]]*true.*/1/p' "$_cbn_state" | head -n 1 | grep -q 1; then
    _cbn_port="$(sed -n 's/.*"proxyPort"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$_cbn_state" | head -n 1)"
  fi
fi
if [ -n "$_cbn_port" ]; then
  _cbn_proxy="http://127.0.0.1:$_cbn_port"
{no_proxy_snippet}
{extra_exports}  unset ALL_PROXY all_proxy
  if [ -z "${{CURSOR_AUTH_TOKEN:-}}" ] && [ -z "${{CURSOR_API_KEY:-}}" ]; then
    exec env \
      HTTPS_PROXY="$_cbn_proxy" \
      HTTP_PROXY="$_cbn_proxy" \
      https_proxy="$_cbn_proxy" \
      http_proxy="$_cbn_proxy" \
      NO_PROXY="$_cbn_no_proxy" \
      no_proxy="$_cbn_no_proxy" \
      NODE_USE_ENV_PROXY=1 \
      NODE_USE_SYSTEM_CA=1 \
      NODE_EXTRA_CA_CERTS="$_cbn_ca" \
      GROK_HTTP_COMPATIBILITY=http1.1 \
      CURSOR_AUTH_TOKEN={token} \
      "$_cbn_grok" "$@"
  fi
  exec env \
    HTTPS_PROXY="$_cbn_proxy" \
    HTTP_PROXY="$_cbn_proxy" \
    https_proxy="$_cbn_proxy" \
    http_proxy="$_cbn_proxy" \
    NO_PROXY="$_cbn_no_proxy" \
    no_proxy="$_cbn_no_proxy" \
    NODE_USE_ENV_PROXY=1 \
    NODE_USE_SYSTEM_CA=1 \
    NODE_EXTRA_CA_CERTS="$_cbn_ca" \
    GROK_HTTP_COMPATIBILITY=http1.1 \
    "$_cbn_grok" "$@"
fi
exec "$_cbn_grok" "$@"
"#
    )
}

fn sanitize_cmd_value(value: &str) -> String {
    value
        .chars()
        .filter(|&ch| ch != '"' && ch != '\r' && ch != '\n')
        .collect()
}

fn render_windows_cmd_launcher(
    data_dir: &Path,
    local_token: &str,
    settings: &GrokCliSettings,
) -> String {
    let dir = data_dir.display();
    let mut extra_sets = String::new();
    for (key, value) in settings.env_overrides() {
        let safe = sanitize_cmd_value(&value);
        let _ = write!(
            extra_sets,
            "  if not defined {key} set \"{key}={safe}\"\r\n"
        );
    }
    format!(
        "@echo off\r\n\
setlocal EnableExtensions\r\n\
rem Managed by Cursor BYOK. Changes are overwritten when reinstalled.\r\n\
set \"_cbn_dir={dir}\"\r\n\
set \"_cbn_state=%_cbn_dir%\\harness.json\"\r\n\
set \"_cbn_ca=%_cbn_dir%\\ca\\ca.crt\"\r\n\
set \"_cbn_port=\"\r\n\
if exist \"%_cbn_state%\" if exist \"%_cbn_ca%\" (\r\n\
  findstr /R /C:\"\\\"enabled\\\"[ \t]*:[ \t]*true\" \"%_cbn_state%\" >nul 2>&1\r\n\
  if not errorlevel 1 (\r\n\
    for /f \"tokens=2 delims=:,\" %%A in ('findstr /R /C:\"\\\"proxyPort\\\"[ \t]*:[ \t]*[0-9][0-9]*\" \"%_cbn_state%\"') do (\r\n\
      for /f \"tokens=1\" %%B in (\"%%A\") do set \"_cbn_port=%%B\"\r\n\
    )\r\n\
  )\r\n\
)\r\n\
if defined _cbn_port (\r\n\
  call :_cbn_merge_no_proxy\r\n\
  set \"HTTPS_PROXY=http://127.0.0.1:%_cbn_port%\"\r\n\
  set \"HTTP_PROXY=http://127.0.0.1:%_cbn_port%\"\r\n\
  set \"ALL_PROXY=\"\r\n\
  set \"NODE_USE_ENV_PROXY=1\"\r\n\
  set \"NODE_USE_SYSTEM_CA=1\"\r\n\
  set \"NODE_EXTRA_CA_CERTS=%_cbn_ca%\"\r\n\
  set \"GROK_HTTP_COMPATIBILITY=http1.1\"\r\n\
{extra_sets}\
  if not defined CURSOR_AUTH_TOKEN if not defined CURSOR_API_KEY (\r\n\
    set \"CURSOR_AUTH_TOKEN={local_token}\"\r\n\
  )\r\n\
)\r\n\
grok %*\r\n\
exit /b %ERRORLEVEL%\r\n\
\r\n\
:_cbn_merge_no_proxy\r\n\
setlocal EnableDelayedExpansion\r\n\
set \"_cbn_out=\"\r\n\
set \"_cbn_seen=,\"\r\n\
set \"_cbn_rest=%NO_PROXY%,localhost,127.0.0.1,::1\"\r\n\
:_cbn_np_loop\r\n\
if not defined _cbn_rest goto :_cbn_np_done\r\n\
for /f \"tokens=1* delims=,;\" %%A in (\"!_cbn_rest!\") do (\r\n\
  set \"_cbn_item=%%~A\"\r\n\
  set \"_cbn_rest=%%B\"\r\n\
)\r\n\
for /f \"tokens=* delims= \t\" %%A in (\"!_cbn_item!\") do set \"_cbn_item=%%A\"\r\n\
if not defined _cbn_item goto :_cbn_np_loop\r\n\
if \"!_cbn_item!\"==\"*\" goto :_cbn_np_loop\r\n\
if /i \"!_cbn_item!\"==\"sh\" goto :_cbn_np_loop\r\n\
if /i \"!_cbn_item!\"==\".sh\" goto :_cbn_np_loop\r\n\
if /i \"!_cbn_item!\"==\"*.sh\" goto :_cbn_np_loop\r\n\
if /i \"!_cbn_item!\"==\"cursor.sh\" goto :_cbn_np_loop\r\n\
if /i \"!_cbn_item:~-10!\"==\".cursor.sh\" goto :_cbn_np_loop\r\n\
if /i \"!_cbn_item:~-14!\"==\".cursor.sh:443\" goto :_cbn_np_loop\r\n\
for /f \"delims=\" %%K in (\"!_cbn_item!\") do (\r\n\
  if /i \"!_cbn_seen:,%%K,=!\"==\"!_cbn_seen!\" (\r\n\
    set \"_cbn_seen=!_cbn_seen!%%K,\"\r\n\
    if defined _cbn_out (\r\n\
      set \"_cbn_out=!_cbn_out!,%%K\"\r\n\
    ) else (\r\n\
      set \"_cbn_out=%%K\"\r\n\
    )\r\n\
  )\r\n\
)\r\n\
goto :_cbn_np_loop\r\n\
:_cbn_np_done\r\n\
endlocal & set \"NO_PROXY=%_cbn_out%\"\r\n\
exit /b 0\r\n"
    )
}

fn has_managed_block(contents: &str) -> bool {
    find_block_span(contents).is_some()
}

fn find_block_span(contents: &str) -> Option<(usize, usize)> {
    let start = contents.find(BLOCK_START)?;
    let after_start = start + BLOCK_START.len();
    let end_rel = contents[after_start..].find(BLOCK_END)?;
    let mut end = after_start + end_rel + BLOCK_END.len();
    if contents[end..].starts_with("\r\n") {
        end += 2;
    } else if contents[end..].starts_with('\n') {
        end += 1;
    }
    Some((start, end))
}

fn upsert_managed_block(existing: &str, block: &str) -> String {
    if let Some((start, end)) = find_block_span(existing) {
        let mut out = String::with_capacity(existing.len() + block.len());
        out.push_str(&existing[..start]);
        out.push_str(block);
        out.push('\n');
        out.push_str(&existing[end..]);
        return out;
    }
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(block);
    out.push('\n');
    out
}

fn remove_managed_block(existing: &str) -> Option<String> {
    let (start, end) = find_block_span(existing)?;
    let before = existing[..start].trim_end_matches('\n');
    let after = existing[end..].trim_start_matches('\n');
    let mut out = String::new();
    if !before.is_empty() {
        out.push_str(before);
        out.push('\n');
    }
    if !after.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(after);
    }
    Some(out)
}

fn has_direct_base_url(config_path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(config_path) else {
        return false;
    };
    contents.lines().any(|line| {
        let trimmed = line.split('#').next().unwrap_or_default().trim();
        trimmed.strip_prefix("base_url").is_some_and(|rest| {
            rest.trim_start()
                .strip_prefix('=')
                .is_some_and(|value| !value.trim().trim_matches('"').trim_matches('\'').is_empty())
        })
    })
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    let temp = path.with_file_name(format!(".{file_name}.cursor-byok.tmp"));
    fs::write(&temp, content)?;
    fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn install_and_uninstall_grokk_preserve_user_rc_lines() {
        let dir = tempdir().unwrap();
        let rc = dir.path().join(".zshrc");
        let original = "export PATH=\"$HOME/.local/bin:$PATH\"\n# user comment\n";
        fs::write(&rc, original).unwrap();

        let store = GrokCliStore::at(
            dir.path().join("data"),
            Some(rc.clone()),
            dir.path().join("config.toml"),
        );
        assert!(!store.status(Some("http://127.0.0.1:61234")).installed);

        store
            .set_installed(super::super::TakeoverIntent::Enabled)
            .unwrap();
        let installed = store.status(Some("http://127.0.0.1:61234"));
        assert!(installed.installed);
        assert!(installed.command.starts_with("export PATH='"));
        assert!(store.posix_launcher().is_file());
        let launcher = fs::read_to_string(store.posix_launcher()).unwrap();
        assert!(launcher.starts_with("#!/bin/sh\n"));
        assert!(launcher.contains("GROK_HTTP_COMPATIBILITY=http1.1"));
        assert!(launcher.contains("https_proxy=\"$_cbn_proxy\""));
        assert!(launcher.contains("http_proxy=\"$_cbn_proxy\""));
        assert!(launcher.contains("unset ALL_PROXY all_proxy"));
        assert!(launcher.contains("NO_PROXY=\"$_cbn_no_proxy\""));
        assert!(launcher.contains("localhost,127.0.0.1,::1"));

        // Reinstalling is idempotent and does not duplicate the managed block.
        store
            .set_installed(super::super::TakeoverIntent::Enabled)
            .unwrap();
        let rc_after = fs::read_to_string(&rc).unwrap();
        assert_eq!(rc_after.matches(BLOCK_START).count(), 1);
        assert!(rc_after.contains("export PATH='"));
        assert!(rc_after.contains(original.trim()));

        store
            .set_installed(super::super::TakeoverIntent::Disabled)
            .unwrap();
        assert!(!store.status(Some("http://127.0.0.1:61234")).installed);
        assert!(!store.posix_launcher().exists());
        assert_eq!(fs::read_to_string(&rc).unwrap(), original);
    }

    #[test]
    fn renders_windows_cmd_launcher_with_setlocal_and_dynamic_port_lookup() {
        let cmd = render_windows_cmd_launcher(
            Path::new(r"C:\Users\demo\.cursor-byok-next"),
            "demo-token",
            &GrokCliSettings::default(),
        );
        assert!(cmd.contains("setlocal EnableExtensions"));
        assert!(cmd.contains(r#"set "_cbn_dir=C:\Users\demo\.cursor-byok-next""#));
        assert!(cmd.contains(r#"set "GROK_HTTP_COMPATIBILITY=http1.1""#));
        assert!(cmd.contains(r#"set "ALL_PROXY=""#));
        assert!(cmd.contains(r#"set "CURSOR_AUTH_TOKEN=demo-token""#));
        assert!(cmd.contains("call :_cbn_merge_no_proxy"));
        assert!(cmd.contains("localhost,127.0.0.1,::1"));
        assert!(cmd.contains("grok %*"));
    }

    #[test]
    fn detects_direct_base_url_override_in_grok_config_ignoring_comments() {
        let dir = tempdir().unwrap();
        let config = dir.path().join("config.toml");
        fs::write(&config, "# base_url = \"http://127.0.0.1:8045/v1\"\n").unwrap();
        assert!(!has_direct_base_url(&config));

        fs::write(
            &config,
            "[model.\"demo\"]\nbase_url = \"http://127.0.0.1:8045/v1\"\n",
        )
        .unwrap();
        assert!(has_direct_base_url(&config));
    }

    #[test]
    fn grok_cli_settings_persist_refresh_launcher_and_populate_one_shot_command() {
        let dir = tempdir().unwrap();
        let rc = dir.path().join(".zshrc");
        let store = GrokCliStore::at(
            dir.path().join("data"),
            Some(rc),
            dir.path().join("config.toml"),
        );

        let initial = store.status(Some("http://127.0.0.1:61234"));
        assert_eq!(initial.settings, GrokCliSettings::default());
        assert!(!initial.command.contains("GROK_PROMPT_SUGGESTIONS"));
        assert!(!initial.command.contains("GROK_TURN_SUMMARY"));

        let custom = GrokCliSettings {
            prompt_suggestions: false,
            prompt_suggestions_model: Some("  custom:acme/fast-suggest  ".to_owned()),
            prompt_suggestions_reasoning_effort: Some(" LOW ".to_owned()),
            turn_summary: false,
            title_refresh: false,
            session_recap: false,
            session_summary_model: Some("  custom:acme/fast-summary  ".to_owned()),
            session_summary_reasoning_effort: Some("High".to_owned()),
        };
        store.set_settings(custom).unwrap();

        let after_save = store.status(Some("http://127.0.0.1:61234"));
        assert!(!after_save.settings.prompt_suggestions);
        assert_eq!(
            after_save.settings.prompt_suggestions_model.as_deref(),
            Some("custom:acme/fast-suggest")
        );
        assert_eq!(
            after_save
                .settings
                .prompt_suggestions_reasoning_effort
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            after_save.settings.session_summary_model.as_deref(),
            Some("custom:acme/fast-summary")
        );
        assert_eq!(
            after_save
                .settings
                .session_summary_reasoning_effort
                .as_deref(),
            Some("high")
        );
        assert!(after_save.command.contains("GROK_PROMPT_SUGGESTIONS='0'"));
        assert!(!after_save.command.contains("GROK_PROMPT_SUGGESTIONS_MODEL"));
        assert!(after_save.command.contains("GROK_TURN_SUMMARY='0'"));
        assert!(after_save.command.contains("GROK_TITLE_REFRESH='0'"));
        assert!(after_save.command.contains("GROK_SESSION_RECAP='0'"));
        assert!(
            after_save
                .command
                .contains("GROK_SESSION_SUMMARY_MODEL='custom:acme/fast-summary'")
        );

        // Installing picks up persisted settings.
        store
            .set_installed(super::super::TakeoverIntent::Enabled)
            .unwrap();
        let launcher = fs::read_to_string(store.posix_launcher()).unwrap();
        assert!(launcher.contains("export GROK_PROMPT_SUGGESTIONS='0'"));
        assert!(launcher.contains("export GROK_TURN_SUMMARY='0'"));
        assert!(launcher.contains("export GROK_SESSION_SUMMARY_MODEL='custom:acme/fast-summary'"));

        // Re-enabling prompt suggestions refreshes the installed launcher with its model.
        store
            .set_settings(GrokCliSettings {
                prompt_suggestions: true,
                prompt_suggestions_model: Some("custom:acme/fast-suggest".to_owned()),
                prompt_suggestions_reasoning_effort: Some("invalid".to_owned()),
                turn_summary: true,
                title_refresh: true,
                session_recap: true,
                session_summary_model: None,
                session_summary_reasoning_effort: Some("low".to_owned()),
            })
            .unwrap();
        let after_refresh = store.status(Some("http://127.0.0.1:61234"));
        assert_eq!(
            after_refresh.settings.prompt_suggestions_reasoning_effort,
            None
        );
        assert_eq!(
            after_refresh.settings.session_summary_reasoning_effort,
            None
        );
        let refreshed = fs::read_to_string(store.posix_launcher()).unwrap();
        assert!(!refreshed.contains("GROK_PROMPT_SUGGESTIONS="));
        assert!(
            refreshed.contains("export GROK_PROMPT_SUGGESTIONS_MODEL='custom:acme/fast-suggest'")
        );
        assert!(!refreshed.contains("GROK_TURN_SUMMARY"));
        assert!(!refreshed.contains("GROK_SESSION_SUMMARY_MODEL"));
    }

    #[test]
    fn windows_cmd_launcher_includes_grok_cli_setting_overrides() {
        let cmd = render_windows_cmd_launcher(
            Path::new(r"C:\Users\demo\.cursor-byok-next"),
            "demo-token",
            &GrokCliSettings {
                prompt_suggestions: false,
                prompt_suggestions_model: None,
                prompt_suggestions_reasoning_effort: None,
                turn_summary: false,
                title_refresh: true,
                session_recap: true,
                session_summary_model: Some("custom:acme/fast-summary".to_owned()),
                session_summary_reasoning_effort: Some("low".to_owned()),
            },
        );
        assert!(
            cmd.contains(
                r#"if not defined GROK_PROMPT_SUGGESTIONS set "GROK_PROMPT_SUGGESTIONS=0""#
            )
        );
        assert!(cmd.contains(r#"if not defined GROK_TURN_SUMMARY set "GROK_TURN_SUMMARY=0""#));
        assert!(cmd.contains(
            r#"if not defined GROK_SESSION_SUMMARY_MODEL set "GROK_SESSION_SUMMARY_MODEL=custom:acme/fast-summary""#
        ));
        assert!(!cmd.contains("GROK_TITLE_REFRESH"));
    }

    #[cfg(unix)]
    #[test]
    fn posix_launcher_overrides_lowercase_proxies_and_unsets_all_proxy() {
        use std::process::Command;

        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        fs::create_dir_all(data_dir.join("ca")).unwrap();
        fs::write(data_dir.join("ca").join("ca.crt"), "stub-ca").unwrap();
        fs::write(
            data_dir.join("harness.json"),
            r#"{"enabled": true, "proxyPort": 61234}"#,
        )
        .unwrap();

        let fake_bin = dir.path().join("fake-bin");
        fs::create_dir_all(&fake_bin).unwrap();
        let fake_grok = fake_bin.join("grok");
        fs::write(
            &fake_grok,
            "#!/bin/sh\nprintf 'HTTPS_PROXY=%s\\nhttps_proxy=%s\\nHTTP_PROXY=%s\\nhttp_proxy=%s\\nALL_PROXY=%s\\nall_proxy=%s\\nNO_PROXY=%s\\nno_proxy=%s\\n' \
\"${HTTPS_PROXY-<unset>}\" \"${https_proxy-<unset>}\" \"${HTTP_PROXY-<unset>}\" \"${http_proxy-<unset>}\" \
\"${ALL_PROXY-<unset>}\" \"${all_proxy-<unset>}\" \"${NO_PROXY-<unset>}\" \"${no_proxy-<unset>}\"\n",
        )
        .unwrap();
        set_executable(&fake_grok).unwrap();

        let store = GrokCliStore::at(
            data_dir,
            Some(dir.path().join(".zshrc")),
            dir.path().join("config.toml"),
        );
        store
            .set_installed(super::super::TakeoverIntent::Enabled)
            .unwrap();

        let path_env = format!(
            "{}:{}",
            fake_bin.display(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned())
        );
        let output = Command::new(store.posix_launcher())
            .env("PATH", path_env)
            .env("HTTPS_PROXY", "http://127.0.0.1:7890")
            .env("https_proxy", "http://127.0.0.1:7890")
            .env("HTTP_PROXY", "http://127.0.0.1:7890")
            .env("http_proxy", "http://127.0.0.1:7890")
            .env("ALL_PROXY", "socks5://127.0.0.1:7890")
            .env("all_proxy", "socks5://127.0.0.1:7890")
            .env("NO_PROXY", "*.corp.internal,*.cursor.sh,*")
            .env("no_proxy", "api2.cursor.sh")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "grokk failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout,
            "HTTPS_PROXY=http://127.0.0.1:61234\n\
https_proxy=http://127.0.0.1:61234\n\
HTTP_PROXY=http://127.0.0.1:61234\n\
http_proxy=http://127.0.0.1:61234\n\
ALL_PROXY=<unset>\n\
all_proxy=<unset>\n\
NO_PROXY=*.corp.internal,localhost,127.0.0.1,::1\n\
no_proxy=*.corp.internal,localhost,127.0.0.1,::1\n"
        );
    }
}
