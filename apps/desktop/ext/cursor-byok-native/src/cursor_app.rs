#[cfg(target_os = "macos")]
mod macos;

#[cfg(any(test, target_os = "macos"))]
use std::sync::Mutex;

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub state: &'static str,
    pub generation: u64,
}

pub(crate) struct Observer {
    pub updates: watch::Receiver<Status>,
    #[cfg(target_os = "macos")]
    native: Option<dispatch2::MainThreadBound<macos::Notifications>>,
}

impl Observer {
    #[cfg(test)]
    pub(crate) fn simulated(updates: watch::Receiver<Status>) -> Self {
        Self {
            updates,
            #[cfg(target_os = "macos")]
            native: None,
        }
    }

    pub async fn start() -> Option<Self> {
        #[cfg(test)]
        if let Some(updates) = nsh_core::prelude::engine_context::<watch::Receiver<Status>>() {
            return Some(Self::simulated(updates.as_ref().clone()));
        }
        #[cfg(target_os = "macos")]
        {
            nsh_core::prelude::run_on_main_thread(macos::subscribe)
                .await
                .ok()
                .flatten()
        }
        #[cfg(not(target_os = "macos"))]
        None
    }
}

#[cfg(target_os = "macos")]
impl Drop for Observer {
    fn drop(&mut self) {
        if let Some(native) = self.native.take() {
            dispatch2::DispatchQueue::main().exec_async(move || drop(native));
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn observations<Identity: PartialEq>()
-> (impl Fn(Vec<Identity>), watch::Receiver<Status>) {
    let (updates, receiver) = watch::channel(Status {
        state: "unknown",
        generation: 0,
    });
    let previous = Mutex::new(Vec::new());
    let observe = move |instances: Vec<Identity>| {
        let mut previous = previous.lock().unwrap();
        let state = match instances.len() {
            0 => "stopped",
            1 => "running",
            _ => "multiple",
        };
        let tracked = !previous.is_empty();
        previous.retain(|instance| instances.contains(instance));
        let ended = tracked && previous.is_empty();
        if previous.is_empty() {
            *previous = instances;
        }
        updates.send_if_modified(|status| {
            if !ended && status.state == state {
                return false;
            }
            status.state = state;
            status.generation += u64::from(ended);
            true
        });
    };
    (observe, receiver)
}
