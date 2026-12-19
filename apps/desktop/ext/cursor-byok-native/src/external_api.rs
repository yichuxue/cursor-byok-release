use std::io::ErrorKind;

use cursor_server::Error;
use nsh_core::prelude::*;

use crate::runtime::{Runtime, gateway_error};

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct ExternalApiState {
    pub enabled: bool,
    pub running: bool,
    pub stopping: bool,
    pub configured_port: i64,
    pub listening_port: Option<i64>,
    pub has_api_key: bool,
    pub error: Option<String>,
}

fn sanitize_error(error: String) -> String {
    if error == "external port unavailable" {
        return error;
    }
    if error == "credentials unavailable" || error == Error::CredentialsUnavailable.to_string() {
        return "credentials unavailable".into();
    }
    if error == "invalid external settings"
        || error == Error::Config("invalid external settings".into()).to_string()
    {
        return "invalid external settings".into();
    }
    "external API start failed".into()
}

impl From<cursor_server::app::ExternalApiState> for ExternalApiState {
    fn from(state: cursor_server::app::ExternalApiState) -> Self {
        Self {
            enabled: state.enabled,
            running: state.running,
            stopping: state.stopping,
            configured_port: i64::from(state.configured_port),
            listening_port: state.listening_port.map(i64::from),
            has_api_key: state.has_api_key,
            error: state.error.map(sanitize_error),
        }
    }
}

fn configure_error(error: Error, enabled: bool) -> String {
    match error {
        Error::Config(message) if message == "external port unavailable" => {
            "external port unavailable"
        }
        Error::Config(message) if message == "invalid external settings" => {
            "invalid external settings"
        }
        Error::Io(source) if source.kind() == ErrorKind::AddrInUse => "external port unavailable",
        error => gateway_error(
            error,
            if enabled {
                "external API start failed"
            } else {
                "external API stop failed"
            },
        ),
    }
    .into()
}

impl Runtime {
    pub async fn configure_external_api(
        &self,
        enabled: bool,
        port: i64,
        api_key: String,
    ) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let port = u16::try_from(port).map_err(|_| "invalid external settings")?;
        if api_key.trim() != api_key {
            return Err("invalid external settings".into());
        }
        gateway
            .configure_external_api(enabled, port, api_key)
            .await
            .map(|_| ())
            .map_err(|error| configure_error(error, enabled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_and_snapshot_errors_preserve_known_codes_without_revealing_internal_messages() {
        for (kind, expected) in [
            (ErrorKind::AddrInUse, "external port unavailable"),
            (ErrorKind::PermissionDenied, "external API start failed"),
        ] {
            let error = std::io::Error::new(kind, "private details");
            assert_eq!(configure_error(error.into(), true), expected);
        }
        assert_eq!(
            configure_error(Error::Config("external port unavailable".into()), true),
            "external port unavailable"
        );
        assert_eq!(
            configure_error(Error::Config("invalid external settings".into()), true),
            "invalid external settings"
        );
        assert_eq!(
            configure_error(Error::Config("private details".into()), true),
            "external API start failed"
        );
        assert_eq!(
            configure_error(Error::CredentialsUnavailable, true),
            "credentials unavailable"
        );
        assert_eq!(
            configure_error(Error::Store("private details".into()), false),
            "external API stop failed"
        );

        assert_eq!(
            sanitize_error("external port unavailable".into()),
            "external port unavailable"
        );
        assert_eq!(
            sanitize_error(Error::CredentialsUnavailable.to_string()),
            "credentials unavailable"
        );
        assert_eq!(
            sanitize_error(Error::Config("invalid external settings".into()).to_string()),
            "invalid external settings"
        );
        assert_eq!(
            sanitize_error(Error::Store("private /path/to/db".into()).to_string()),
            "external API start failed"
        );
    }
}
