//! Owns the background Tokio runtime, embedded Cursor BYOK server, and GPUI↔Tokio bridge.
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cursor_server::{
    App as ServerApp, Config, Result, control::ControlService, local_app::CursorHarness,
    network::NetworkClients, store::DesktopSettings,
};
use gpui_kit::Global;
use parking_lot::Mutex;
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct DesktopRuntime {
    inner: Arc<Inner>,
}

impl Global for DesktopRuntime {}

struct Inner {
    _tokio_rt: tokio::runtime::Runtime,
    handle: Handle,
    control: ControlService,
    clients: NetworkClients,
    harness: CursorHarness,
    shutdown: CancellationToken,
    server_task: Mutex<Option<JoinHandle<Result<()>>>>,
    exiting: AtomicBool,
    show_dock_icon: AtomicBool,
}

impl DesktopRuntime {
    pub fn start() -> Result<(Self, DesktopSettings)> {
        let tokio_rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("cursor-byok-worker")
            .build()
            .map_err(cursor_server::Error::Io)?;
        let handle = tokio_rt.handle().clone();

        let (control, clients, harness, _server_addr, desktop_settings, shutdown, task) = tokio_rt
            .block_on(async {
                let mut config = Config::desktop()?;
                config.app_version = env!("CARGO_PKG_VERSION").into();
                let server = ServerApp::new(config).await?;
                let listener = server.bind().await?;
                let address = listener.local_addr()?;
                let control = server.control();
                let clients = server.clients();
                let harness = server.harness();
                let desktop_settings = server.store().desktop_settings().await.unwrap_or_default();

                let shutdown = CancellationToken::new();
                let server_shutdown = shutdown.clone();
                let task = tokio::spawn(async move {
                    let result = server.serve_on(listener, server_shutdown).await;
                    if let Err(error) = &result {
                        tracing::error!(%error, "desktop server stopped unexpectedly");
                    }
                    result
                });
                Ok::<_, cursor_server::Error>((
                    control,
                    clients,
                    harness,
                    address,
                    desktop_settings,
                    shutdown,
                    task,
                ))
            })?;

        let show_dock_icon = desktop_settings.show_dock_icon;
        Ok((
            Self {
                inner: Arc::new(Inner {
                    _tokio_rt: tokio_rt,
                    handle,
                    control,
                    clients,
                    harness,
                    shutdown,
                    server_task: Mutex::new(Some(task)),
                    exiting: AtomicBool::new(false),
                    show_dock_icon: AtomicBool::new(show_dock_icon),
                }),
            },
            desktop_settings,
        ))
    }

    pub fn clients(&self) -> NetworkClients {
        self.inner.clients.clone()
    }

    pub fn show_dock_icon(&self) -> bool {
        self.inner.show_dock_icon.load(Ordering::Acquire)
    }

    pub fn set_show_dock_icon(&self, visible: bool) {
        self.inner.show_dock_icon.store(visible, Ordering::Release);
    }

    pub fn preserve_settings_for_update(&self, preserve: bool) {
        self.inner
            .harness
            .set_preserve_settings_on_shutdown(preserve);
    }

    /// Runs an async closure on the background Tokio runtime and resolves via oneshot
    /// so a GPUI `cx.spawn` task can `.await` it without needing a Tokio context.
    pub fn call<F, Fut, T>(&self, work: F) -> oneshot::Receiver<T>
    where
        F: FnOnce(ControlService) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let control = self.inner.control.clone();
        self.inner.handle.spawn(async move {
            let output = work(control).await;
            let _ = tx.send(output);
        });
        rx
    }

    /// Runs an arbitrary async task on the background Tokio runtime.
    pub fn spawn_tokio<Fut, T>(&self, fut: Fut) -> oneshot::Receiver<T>
    where
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.inner.handle.spawn(async move {
            let _ = tx.send(fut.await);
        });
        rx
    }

    /// Initiates graceful server + MITM proxy shutdown once; returns `false` if already exiting.
    pub fn begin_shutdown(&self) -> Option<oneshot::Receiver<()>> {
        if self.inner.exiting.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.inner.shutdown.cancel();
        let server = self.inner.server_task.lock().take();
        let (tx, rx) = oneshot::channel();
        self.inner.handle.spawn(async move {
            if let Some(server) = server {
                match tokio::time::timeout(Duration::from_secs(11), server).await {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(error))) => tracing::error!(%error, "desktop server shutdown failed"),
                    Ok(Err(error)) => tracing::error!(%error, "desktop server task failed"),
                    Err(_) => tracing::warn!("desktop server shutdown timed out"),
                }
            }
            let _ = tx.send(());
        });
        Some(rx)
    }
}
