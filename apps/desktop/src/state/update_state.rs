//! Foreground GPUI `Entity<UpdateState>` managing background OSS update checks,
//! download progress, and seamless Cursor-proxy-preserving relaunch.
use std::time::Duration;

use gpui_kit::Context;

use crate::{
    i18n::t,
    platform::window::{AppStateGlobal, request_quit},
    runtime::DesktopRuntime,
    update::{self, AvailableUpdate, UpdateProgress},
};

pub struct UpdateState {
    pub checking: bool,
    pub available: Option<AvailableUpdate>,
    pub dialog_open: bool,
    pub installing: bool,
    pub progress: Option<UpdateProgress>,
    pub error: Option<String>,
}

impl UpdateState {
    pub fn new() -> Self {
        Self {
            checking: false,
            available: None,
            dialog_open: false,
            installing: false,
            progress: None,
            error: None,
        }
    }

    pub fn start_periodic_checks(&mut self, cx: &mut Context<Self>) {
        self.check_now(false, cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(6 * 3600))
                    .await;
                let Some(entity) = this.upgrade() else {
                    break;
                };
                entity.update(cx, |state, cx| {
                    state.check_now(false, cx);
                });
            }
        })
        .detach();
    }

    pub fn check_now(&mut self, open_dialog_if_found: bool, cx: &mut Context<Self>) {
        if self.checking || self.installing {
            return;
        }
        self.checking = true;
        self.error = None;
        cx.notify();

        let runtime = cx.global::<DesktopRuntime>().clone();
        let clients = runtime.clients();
        let rx = runtime.spawn_tokio(async move { update::check_for_update(&clients).await });

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    state.checking = false;
                    let mut manual_toast = None;
                    match outcome {
                        Ok(Ok(Some(found))) => {
                            state.available = Some(found);
                            if open_dialog_if_found {
                                state.dialog_open = true;
                            }
                        }
                        Ok(Ok(None)) => {
                            state.available = None;
                            if open_dialog_if_found {
                                manual_toast = Some((false, t("已是最新版本")));
                            }
                        }
                        Ok(Err(error)) => {
                            if open_dialog_if_found {
                                state.error = Some(error);
                                manual_toast = Some((true, t("检查更新失败")));
                            }
                        }
                        Err(_) => {}
                    }
                    cx.notify();
                    if let Some((is_err, msg)) = manual_toast
                        && let Some(global) = cx.try_global::<AppStateGlobal>().cloned()
                    {
                        global.0.update(cx, |s, cx| {
                            if is_err {
                                s.toast_error(msg, cx);
                            } else {
                                s.toast_info(msg, cx);
                            }
                        });
                    }
                });
            }
        })
        .detach();
    }

    pub fn open_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog_open = true;
        self.error = None;
        cx.notify();
    }

    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.installing {
            self.dialog_open = false;
            cx.notify();
        }
    }

    pub fn install_available(&mut self, cx: &mut Context<Self>) {
        let Some(target_update) = self.available.clone() else {
            return;
        };
        if self.installing {
            return;
        }
        self.installing = true;
        self.error = None;
        self.progress = Some(UpdateProgress {
            downloaded: 0,
            total: None,
        });
        cx.notify();

        let runtime = cx.global::<DesktopRuntime>().clone();
        let clients = runtime.clients();
        let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel::<UpdateProgress>();

        let rx = runtime.spawn_tokio(async move {
            let bytes = update::download_and_verify(&clients, &target_update, |progress| {
                let _ = prog_tx.send(progress);
            })
            .await?;
            update::stage_and_spawn_relaunch(&bytes).await
        });

        let weak_prog = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            while let Some(progress) = prog_rx.recv().await {
                let Some(entity) = weak_prog.upgrade() else {
                    break;
                };
                entity.update(cx, |state, cx| {
                    state.progress = Some(progress);
                    cx.notify();
                });
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            let result = rx.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| match result {
                    Ok(Ok(macos_bundle)) => {
                        cx.global::<DesktopRuntime>()
                            .preserve_settings_for_update(true);
                        if let Some(bundle) = macos_bundle {
                            update::relaunch_macos_bundle(&bundle);
                        }
                        request_quit(cx);
                    }
                    Ok(Err(error)) => {
                        state.installing = false;
                        state.error = Some(error);
                        cx.notify();
                    }
                    Err(_) => {
                        state.installing = false;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}
