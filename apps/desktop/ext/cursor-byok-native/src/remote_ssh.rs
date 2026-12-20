use cursor_server::Error;
use nsh_core::prelude::*;

use crate::runtime::{Runtime, gateway_error};

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct RemoteSshHost {
    pub alias: String,
    pub hostname: Option<String>,
    pub forwarded_port: Option<i64>,
    pub status: String,
    pub cursor_used: bool,
}

impl From<cursor_server::app::RemoteSshHost> for RemoteSshHost {
    fn from(host: cursor_server::app::RemoteSshHost) -> Self {
        use cursor_server::app::RemoteSshStatus;
        let status = match host.status {
            RemoteSshStatus::Unconfigured => "unconfigured",
            RemoteSshStatus::Configured => "configured",
            RemoteSshStatus::Outdated => "outdated",
        }
        .into();
        Self {
            alias: host.alias,
            hostname: host.hostname,
            forwarded_port: host.forwarded_port.map(i64::from),
            status,
            cursor_used: host.cursor_used,
        }
    }
}

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct RemoteSshRemoveResult {
    pub alias: String,
    pub remote_cleaned: bool,
}

impl From<cursor_server::app::RemoteSshRemoveResult> for RemoteSshRemoveResult {
    fn from(result: cursor_server::app::RemoteSshRemoveResult) -> Self {
        Self {
            alias: result.alias,
            remote_cleaned: result.remote_cleaned,
        }
    }
}

fn remote_ssh_error(error: Error, fallback: &'static str) -> String {
    match error {
        Error::Config(message)
            if matches!(
                message.as_str(),
                "remote ssh proxy unavailable"
                    | "remote ssh host not found"
                    | "remote ssh not installed"
                    | "remote ssh auth failed"
                    | "remote ssh env rejected"
                    | "remote ssh timeout"
                    | "remote ssh failed"
            ) =>
        {
            message
        }
        other => gateway_error(other, fallback).into(),
    }
}

impl Runtime {
    pub async fn remote_ssh_hosts(&self) -> Result<Vec<RemoteSshHost>, String> {
        let gateway = self.gateway().await?;
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err("gateway closed".into()),
            result = gateway.remote_ssh_hosts() => result
                .map(|hosts| hosts.into_iter().map(RemoteSshHost::from).collect())
                .map_err(|error| remote_ssh_error(error, "remote ssh list failed")),
        }
    }

    pub async fn configure_remote_ssh(&self, alias: String) -> Result<RemoteSshHost, String> {
        let gateway = self.gateway().await?;
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err("gateway closed".into()),
            result = gateway.configure_remote_ssh(&alias) => result
                .map(RemoteSshHost::from)
                .map_err(|error| remote_ssh_error(error, "remote ssh failed")),
        }
    }

    pub async fn remove_remote_ssh(&self, alias: String) -> Result<RemoteSshRemoveResult, String> {
        let gateway = self.gateway().await?;
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err("gateway closed".into()),
            result = gateway.remove_remote_ssh(&alias) => result
                .map(RemoteSshRemoveResult::from)
                .map_err(|error| remote_ssh_error(error, "remote ssh failed")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_ssh_errors_map_known_codes_without_leaking_internals() {
        for code in [
            "remote ssh proxy unavailable",
            "remote ssh host not found",
            "remote ssh not installed",
            "remote ssh auth failed",
            "remote ssh env rejected",
            "remote ssh timeout",
            "remote ssh failed",
        ] {
            assert_eq!(
                remote_ssh_error(Error::Config(code.into()), "fallback"),
                code
            );
        }
        assert_eq!(
            remote_ssh_error(
                Error::Config("internal secret path".into()),
                "remote ssh failed"
            ),
            "remote ssh failed"
        );
    }
}
