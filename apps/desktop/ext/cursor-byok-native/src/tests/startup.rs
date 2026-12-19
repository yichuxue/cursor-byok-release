use tokio::sync::watch;

use super::{call_query, desktop, unopened_fixture};
use crate::{
    cursor_app::{Observer, Status},
    runtime::gateway_error,
};

#[test]
fn only_typed_credentials_errors_override_the_generic_operation_message() {
    use cursor_server::Error;

    let message = |error| gateway_error(error, "gateway initialization failed");
    assert_eq!(
        message(Error::CredentialsUnavailable),
        "credentials unavailable"
    );
    for error in [
        Error::Provider("credentials unavailable".into()),
        Error::Config("credentials unavailable".into()),
        Error::Store("untrusted diagnostics".into()),
    ] {
        assert_eq!(message(error), "gateway initialization failed");
    }
}

#[tokio::test]
async fn queries_and_observers_cannot_initialize_storage_before_start() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    assert!(runtime.snapshot().await.is_err());
    assert!(runtime.call_page(call_query()).await.is_err());
    assert!(runtime.call_attempts("call".into()).await.is_err());
    assert!(runtime.overview(0, 1, vec![]).await.is_err());
    assert!(runtime.model_pricing("model").await.is_err());
    assert!(runtime.initialize_ca().await.is_err());
    assert!(
        runtime
            .configure_external_api(true, 0, "a".repeat(32))
            .await
            .is_err()
    );
    assert!(runtime.subscribe().is_none());
    let (observed, updates) = watch::channel(Status {
        state: "running",
        generation: 0,
    });
    assert!(
        runtime
            .resume_cursor_observer(Observer::simulated(updates))
            .await
            .is_err()
    );
    assert!(observed.is_closed());
    assert!(runtime.set_cursor_enabled(true, None).await.is_err());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    runtime.shutdown().await;
    assert!(runtime.start().await.is_err());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn failed_start_requires_an_explicit_retry_and_concurrent_starts_share_one_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let owner = desktop(&directory).await;
    let initial = owner.snapshot().await.unwrap();
    assert_eq!(initial.cursor_proxy.ca_state, "missing");
    assert!(initial.cursor_proxy.ca_install_command.is_none());
    assert_eq!(
        owner.set_cursor_enabled(true, None).await.unwrap_err(),
        "ca trust required"
    );
    assert!(!owner.initialize_ca().await.unwrap());
    let initialized = owner.snapshot().await.unwrap();
    assert_eq!(initialized.cursor_proxy.ca_state, "untrusted");
    assert!(initialized.cursor_proxy.ca_install_command.is_some());

    let runtime = unopened_fixture(&directory);
    assert!(runtime.start().await.is_err());
    owner.shutdown().await;
    assert!(runtime.snapshot().await.is_err());
    assert!(runtime.subscribe().is_none());
    let (first, second) = tokio::join!(runtime.start(), runtime.start());
    assert!(!first.unwrap());
    assert!(!second.unwrap());
    let reopened = runtime.snapshot().await.unwrap();
    assert!(!reopened.cursor_enabled);
    assert_eq!(reopened.cursor_proxy.ca_state, "untrusted");
    assert!(reopened.cursor_proxy.ca_install_command.is_some());
    let (_, stopped) = runtime.subscribe().unwrap();
    runtime.shutdown().await;
    assert!(stopped.is_cancelled());
    assert!(runtime.subscribe().is_none());
    assert!(runtime.initialize_ca().await.is_err());
    assert!(runtime.start().await.is_err());
}

#[tokio::test]
async fn invalid_ca_reinitializes_to_untrusted_and_reveals_install_command() {
    let directory = tempfile::tempdir().unwrap();
    let ca_dir = directory.path().join("ca");
    std::fs::create_dir_all(&ca_dir).unwrap();
    std::fs::write(ca_dir.join("ca.crt"), "corrupt-cert").unwrap();
    std::fs::write(ca_dir.join("ca.key"), "corrupt-key").unwrap();

    let runtime = desktop(&directory).await;
    let initial = runtime.snapshot().await.unwrap();
    assert_eq!(initial.cursor_proxy.ca_state, "invalid");
    assert!(initial.cursor_proxy.ca_install_command.is_none());
    assert_eq!(
        runtime.set_cursor_enabled(true, None).await.unwrap_err(),
        "ca trust required"
    );

    assert!(!runtime.initialize_ca().await.unwrap());
    let repaired = runtime.snapshot().await.unwrap();
    assert_eq!(repaired.cursor_proxy.ca_state, "untrusted");
    assert!(repaired.cursor_proxy.ca_install_command.is_some());
    assert_eq!(
        runtime.set_cursor_enabled(true, None).await.unwrap_err(),
        "ca trust required"
    );
    runtime.shutdown().await;
}
