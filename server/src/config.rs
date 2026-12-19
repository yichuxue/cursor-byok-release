//! Loads and validates process-level server configuration.
use std::{env, fs, net::SocketAddr, path::PathBuf, time::Duration};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use crate::{store::Credentials, Error, Result};

const DATA_DIR_NAME: &str = ".cursor-byok-v3";
const DATABASE_FILE_NAME: &str = "cursor-byok.db";
const DEFAULT_PROVIDER_REQUEST_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub fn managed_data_dir() -> Result<PathBuf> {
    private_data_dir(default_data_dir()?)
}

fn default_data_dir() -> Result<PathBuf> {
    if let Some(path) = env::var_os("CURSOR_DATA_DIR") {
        let path = PathBuf::from(path);
        if !path.is_absolute() || path.parent().is_none() {
            return Err(Error::Config(
                "CURSOR_DATA_DIR must be an absolute application directory".into(),
            ));
        }
        return Ok(path.join(DATA_DIR_NAME));
    }
    let home_dir = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    Ok(home_dir.join(DATA_DIR_NAME))
}

fn private_data_dir(data_dir: PathBuf) -> Result<PathBuf> {
    fs::create_dir_all(&data_dir)?;
    #[cfg(unix)]
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700))?;
    Ok(data_dir)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
}

#[derive(Clone)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub request_url: String,
    pub api_key: String,
    pub custom_headers: reqwest::header::HeaderMap,
    pub max_output_tokens: Option<u64>,
    pub request_timeout: Duration,
    pub allowed_body_fields: Option<std::collections::HashSet<String>>,
}

#[derive(Clone)]
pub struct Config {
    pub listen_addr: SocketAddr,
    pub database_url: String,
    pub(crate) credentials: Credentials,
    pub provider_request_timeout: Duration,
    pub provider_stream_idle_timeout: Duration,
    pub app_version: String,
}

impl Config {
    pub fn desktop() -> Result<Self> {
        Self::desktop_in(default_data_dir()?)
    }

    pub(crate) fn desktop_in(data_dir: PathBuf) -> Result<Self> {
        Ok(Self {
            listen_addr: "127.0.0.1:0"
                .parse()
                .expect("desktop listen address is static"),
            database_url: database_url_for_dir(&private_data_dir(data_dir)?)?,
            #[cfg(not(test))]
            credentials: Credentials::system(),
            #[cfg(test)]
            credentials: Credentials::fixture(),
            provider_request_timeout: DEFAULT_PROVIDER_REQUEST_TIMEOUT,
            provider_stream_idle_timeout: DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
            app_version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

fn database_url_for_dir(data_dir: &std::path::Path) -> Result<String> {
    let database_path = data_dir.join(DATABASE_FILE_NAME);
    let database_path = database_path
        .to_str()
        .ok_or_else(|| Error::Config("database path is not valid UTF-8".into()))?;
    let encoded = database_path.replace('%', "%25").replace('?', "%3F");
    Ok(format!("sqlite://{encoded}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_timeout_defaults_match_runtime_boundaries() {
        assert_eq!(
            DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
            Duration::from_secs(30 * 60)
        );
        assert_eq!(
            DEFAULT_PROVIDER_REQUEST_TIMEOUT,
            Duration::from_secs(60 * 60)
        );
    }
}
