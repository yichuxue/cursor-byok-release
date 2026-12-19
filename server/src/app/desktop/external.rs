use std::{io::ErrorKind, net::Ipv4Addr, sync::Arc};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::Response,
};
use parking_lot::Mutex;
use tokio::{
    net::TcpListener,
    sync::{watch, Mutex as AsyncMutex},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::DesktopGateway;
use crate::{
    api::byok::{self, LocalAccess, NativeForwarder},
    network::NetworkClients,
    store::{
        validate_external_api_key, validate_external_api_port, ExternalApiSettings,
        ExternalApiView, Store,
    },
    Config, Error, Result,
};

mod listener;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalApiState {
    pub enabled: bool,
    pub running: bool,
    pub stopping: bool,
    pub configured_port: u16,
    pub listening_port: Option<u16>,
    pub has_api_key: bool,
    pub error: Option<String>,
}

pub(super) struct ExternalApi {
    native: NativeForwarder,
    reconfigure: AsyncMutex<()>,
    active: Arc<Mutex<Option<Session>>>,
    last_error: Mutex<Option<String>>,
}

struct Session {
    id: String,
    port: u16,
    stop: CancellationToken,
    drained: watch::Receiver<()>,
}

struct SessionGuard {
    active: Arc<Mutex<Option<Session>>>,
    id: String,
    changes: watch::Sender<()>,
    done: watch::Sender<()>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.active.lock().take_if(|session| session.id == self.id);
        self.changes.send_replace(());
        self.done.send_replace(());
    }
}

async fn receive_upload(
    State(shutdown): State<CancellationToken>,
    request: Request,
    next: Next,
) -> Response {
    let response = next.run(request);
    tokio::pin!(response);
    tokio::select! {
        biased;
        () = shutdown.cancelled() => {
            let mut interrupted = Response::new(Body::empty());
            *interrupted.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            interrupted
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
            interrupted
        }
        response = &mut response => response,
    }
}

impl ExternalApi {
    pub(super) fn new(store: &Store, clients: &NetworkClients, config: &Config) -> Self {
        Self {
            native: NativeForwarder::new(
                store.clone(),
                clients.clone(),
                config.provider_request_timeout,
                config.provider_stream_idle_timeout,
            ),
            reconfigure: AsyncMutex::new(()),
            active: Arc::default(),
            last_error: Mutex::new(None),
        }
    }

    pub(super) async fn stop(&self, changes: &watch::Sender<()>) -> Result<bool> {
        let _guard = self.reconfigure.lock().await;
        self.stop_locked(changes).await
    }

    async fn stop_locked(&self, changes: &watch::Sender<()>) -> Result<bool> {
        let mut drained = {
            let active = self.active.lock();
            let Some(session) = active.as_ref() else {
                return Ok(false);
            };
            session.stop.cancel();
            changes.send_replace(());
            session.drained.clone()
        };
        drained.changed().await.map_err(|_| Error::Cancelled)?;
        Ok(true)
    }

    fn snapshot(&self, view: ExternalApiView) -> ExternalApiState {
        let active = self.active.lock();
        let error = self.last_error.lock().clone();
        match active.as_ref() {
            Some(session) => {
                let stopping = session.stop.is_cancelled();
                ExternalApiState {
                    enabled: view.enabled,
                    running: !stopping,
                    stopping,
                    configured_port: view.port,
                    listening_port: Some(session.port),
                    has_api_key: view.has_api_key,
                    error,
                }
            }
            None => ExternalApiState {
                enabled: view.enabled,
                running: false,
                stopping: false,
                configured_port: view.port,
                listening_port: None,
                has_api_key: view.has_api_key,
                error,
            },
        }
    }
}

impl Drop for ExternalApi {
    fn drop(&mut self) {
        if let Some(session) = self.active.lock().as_ref() {
            session.stop.cancel();
        }
    }
}

async fn bind_external_listener(port: u16) -> Result<(TcpListener, u16)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| {
            if error.kind() == ErrorKind::AddrInUse {
                Error::Config("external port unavailable".into())
            } else {
                Error::Io(error)
            }
        })?;
    let address = listener.local_addr()?;
    if address.ip() != Ipv4Addr::LOCALHOST || address.port() < 1024 {
        return Err(Error::Config("invalid external listener".into()));
    }
    Ok((listener, address.port()))
}

fn listener_error_message(error: &Error) -> String {
    match error {
        Error::Config(msg) if msg == "external port unavailable" => msg.clone(),
        other => other.to_string(),
    }
}

impl DesktopGateway {
    pub(super) async fn auto_start_external_api(&self) {
        let _guard = self.external.reconfigure.lock().await;
        if self.external.active.lock().is_some() {
            return;
        }
        let view = match self.store.external_api_view().await {
            Ok(view) => view,
            Err(err) => {
                tracing::warn!(%err, "External API settings unreadable on startup");
                *self.external.last_error.lock() = Some(err.to_string());
                self.store.call_changes.send_replace(());
                return;
            }
        };
        if !view.enabled {
            return;
        }
        let result: Result<()> = async {
            let (current, key) = self.store.stored_external_api_config().await?;
            if !current.enabled {
                return Ok(());
            }
            let key = key.ok_or_else(|| Error::Config("invalid external settings".into()))?;
            validate_external_api_key(&key)?;
            let (listener, listening_port) = bind_external_listener(current.port).await?;
            self.spawn_external_listener(listener, listening_port, Zeroizing::new(key));
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                *self.external.last_error.lock() = None;
                self.store.call_changes.send_replace(());
            }
            Err(err) => {
                let message = listener_error_message(&err);
                if message == "external port unavailable" {
                    tracing::warn!(
                        port = view.port,
                        "External API auto-start failed: port unavailable"
                    );
                } else {
                    tracing::warn!(%err, "External API auto-start skipped on startup");
                }
                *self.external.last_error.lock() = Some(message);
                self.store.call_changes.send_replace(());
            }
        }
    }

    pub async fn external_api(&self) -> Result<ExternalApiState> {
        let view = self.store.external_api_view().await?;
        Ok(self.external.snapshot(view))
    }

    pub async fn configure_external_api(
        &self,
        enabled: bool,
        port: u16,
        api_key: String,
    ) -> Result<ExternalApiState> {
        let _guard = self.external.reconfigure.lock().await;
        validate_external_api_port(port)?;
        let trimmed_key = api_key.trim().to_owned();
        if !trimmed_key.is_empty() {
            validate_external_api_key(&trimmed_key)?;
        }

        if !enabled {
            let _ = self.external.stop_locked(&self.store.call_changes).await?;
            let view = self
                .store
                .set_external_api_settings(ExternalApiSettings {
                    enabled: false,
                    port,
                    api_key: trimmed_key,
                })
                .await?;
            *self.external.last_error.lock() = None;
            self.store.call_changes.send_replace(());
            return Ok(self.external.snapshot(view));
        }

        let resolved_key = if !trimmed_key.is_empty() {
            Zeroizing::new(trimmed_key.clone())
        } else {
            let (_, existing) = self.store.stored_external_api_config().await?;
            let existing =
                existing.ok_or_else(|| Error::Config("invalid external settings".into()))?;
            validate_external_api_key(&existing)?;
            Zeroizing::new(existing)
        };

        let current_listening_port = self
            .external
            .active
            .lock()
            .as_ref()
            .map(|session| session.port);
        let rebinding_same_port = port != 0 && current_listening_port == Some(port);

        let (listener, listening_port, view) = if rebinding_same_port {
            let view = self
                .store
                .set_external_api_settings(ExternalApiSettings {
                    enabled: true,
                    port,
                    api_key: trimmed_key,
                })
                .await?;
            let _ = self.external.stop_locked(&self.store.call_changes).await?;
            let (listener, listening_port) = match bind_external_listener(port).await {
                Ok(bound) => bound,
                Err(err) => {
                    *self.external.last_error.lock() = Some(listener_error_message(&err));
                    self.store.call_changes.send_replace(());
                    return Err(err);
                }
            };
            (listener, listening_port, view)
        } else {
            let (listener, listening_port) = bind_external_listener(port).await?;
            let view = self
                .store
                .set_external_api_settings(ExternalApiSettings {
                    enabled: true,
                    port,
                    api_key: trimmed_key,
                })
                .await?;
            let _ = self.external.stop_locked(&self.store.call_changes).await?;
            (listener, listening_port, view)
        };

        *self.external.last_error.lock() = None;
        self.spawn_external_listener(listener, listening_port, resolved_key);
        self.store.call_changes.send_replace(());
        Ok(self.external.snapshot(view))
    }

    fn spawn_external_listener(
        &self,
        listener: TcpListener,
        listening_port: u16,
        key: Zeroizing<String>,
    ) {
        let active = self.external.active.clone();
        let mut slot = active.lock();
        let stop = CancellationToken::new();
        let router = byok::desktop_router(
            self.store.clone(),
            self.provider.clone(),
            self.external.native.clone(),
            stop.clone(),
            LocalAccess {
                key: Arc::new(key),
                invocations: self.budget.invocations.clone(),
            },
        )
        .layer(from_fn_with_state(stop.clone(), receive_upload));
        let (done, drained) = watch::channel(());
        let id = Uuid::new_v4().to_string();
        *slot = Some(Session {
            id: id.clone(),
            port: listening_port,
            stop: stop.clone(),
            drained,
        });
        drop(slot);
        let guard = SessionGuard {
            active,
            id,
            changes: self.store.call_changes.clone(),
            done,
        };
        tokio::spawn(async move {
            let _guard = guard;
            listener::serve(listener, router, stop).await;
        });
    }
}
