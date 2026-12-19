use std::{ptr::NonNull, sync::Arc};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::{MainThreadMarker, rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, ns_string,
};

use super::{Observer, observations};

pub(super) struct Notifications {
    center: Retained<NSNotificationCenter>,
    tokens: [Retained<ProtocolObject<dyn NSObjectProtocol>>; 3],
}

impl Drop for Notifications {
    fn drop(&mut self) {
        for token in &self.tokens {
            unsafe { self.center.removeObserver(token.as_ref()) };
        }
    }
}

fn instances() -> Vec<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!(
        "com.todesktop.230313mzl4w4u92"
    ))
    .to_vec()
    .into_iter()
    .filter(|app| !app.isTerminated())
    .collect()
}

pub(super) fn subscribe() -> Option<Observer> {
    let main = MainThreadMarker::new()?;
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let queue = NSOperationQueue::mainQueue();
    let (observe, updates) = observations();
    let initial = Arc::new(observe);
    let notify = initial.clone();
    let refresh = RcBlock::new(move |_: NonNull<NSNotification>| notify(instances()));
    let tokens = unsafe {
        [
            NSWorkspaceDidLaunchApplicationNotification,
            NSWorkspaceDidTerminateApplicationNotification,
            NSWorkspaceDidWakeNotification,
        ]
        .map(|name| {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&queue),
                &refresh,
            )
        })
    };
    initial(instances());
    Some(Observer {
        updates,
        native: Some(MainThreadBound::new(Notifications { center, tokens }, main)),
    })
}
