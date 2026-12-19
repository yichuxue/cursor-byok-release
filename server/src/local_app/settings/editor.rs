use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

pub struct EditorProxy {
    pub address: SocketAddr,
    requests: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl EditorProxy {
    pub fn contacts(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }
}

impl Drop for EditorProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn reject(mut stream: TcpStream, requests: Arc<AtomicUsize>) {
    if matches!(stream.read(&mut [0; 8192]).await, Ok(1..)) {
        requests.fetch_add(1, Ordering::Relaxed);
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .await;
    }
}

impl IsolatedEditorProfile {
    pub async fn start_proxy(&self) -> Result<EditorProxy> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        self.apply(address)?;
        let requests = Arc::new(AtomicUsize::new(0));
        let observed = requests.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = connections.join_next(), if !connections.is_empty() => (),
                    result = listener.accept(), if connections.len() < 64 => {
                        let Ok((stream, _)) = result else { break };
                        connections.spawn(timeout(Duration::from_secs(5), reject(stream, observed.clone())));
                    }
                }
            }
        });
        Ok(EditorProxy {
            address,
            requests,
            task,
        })
    }

    pub fn assert_restored(&self) {
        self.ensure_inactive().unwrap();
        let receipt = Change::load(self.settings.receipt.clone()).unwrap();
        let owned = self.settings.ownership(&receipt).unwrap().unwrap().desktop;
        let mut expected = settings(self);
        for (key, written) in owned.written {
            if expected.get(&key) == Some(&written) {
                match owned.original.get(&key) {
                    Some(original) => expected.insert(key, original.clone()),
                    None => expected.remove(&key),
                };
            }
        }
        self.restore().unwrap();
        assert_eq!(settings(self), expected);
        assert!(!self.settings.receipt.try_exists().unwrap());
    }
}

fn settings(profile: &IsolatedEditorProfile) -> Settings {
    let path = desktop_settings_path(profile.home()).unwrap();
    jsonc::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn rejecting_proxy_counts_connections_and_preserves_editor_changes() {
    let profile = IsolatedEditorProfile::new().unwrap();
    let proxy = profile.start_proxy().await.unwrap();
    assert_eq!(proxy.contacts(), 0);
    let mut stream = TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(b"CONNECT example.invalid:443 HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 403 Forbidden\r\n"));
    assert_eq!(proxy.contacts(), 1);
    let mut changed = settings(&profile);
    changed.insert("editor.fontSize".into(), json!(16));
    changed.insert("http.proxySupport".into(), json!("off"));
    std::fs::write(
        desktop_settings_path(profile.home()).unwrap(),
        serde_json::to_vec(&changed).unwrap(),
    )
    .unwrap();
    profile.assert_restored();
    let restored = settings(&profile);
    assert_eq!(restored["editor.fontSize"], 16);
    assert_eq!(restored["http.proxySupport"], "off");
    assert_eq!(restored["http.proxy"], "");
    let task = proxy.task.abort_handle();
    drop(proxy);
    timeout(Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("proxy listener remained alive after drop");
}

#[tokio::test]
#[ignore = "launches an isolated Cursor process"]
async fn isolated_cursor_uses_and_restores_rust_managed_proxy_settings() {
    let profile = IsolatedEditorProfile::new().unwrap();
    let original = settings(&profile);
    let proxy = profile.start_proxy().await.unwrap();
    let endpoint = format!("http://{}", proxy.address);

    let managed = settings(&profile);
    assert_eq!(managed["http.proxy"], endpoint);
    assert_eq!(managed["http.noProxy"], original["http.noProxy"]);
    assert_eq!(managed["telemetry.telemetryLevel"], "off");
    assert_eq!(managed["update.mode"], "none");

    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../support/cursor-editor-check.mjs")
        .canonicalize()
        .unwrap();
    let output = tokio::process::Command::new("node")
        .arg(script)
        .env("CURSOR_TEST_PROFILE_ROOT", profile.home())
        .env("CURSOR_TEST_USER_DATA_DIR", profile.user_data_dir())
        .env("CURSOR_TEST_PROXY", endpoint)
        .output()
        .await
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["scenario"], "catalog");
    assert!(report.get("gateway").is_none());
    match (output.status.code(), report["status"].as_str()) {
        (Some(2), Some("provider-not-listed")) => {
            assert_eq!(report["inferenceCalls"], 0);
        }
        (Some(0), Some("extension-model-call-completed")) => {
            assert!(report["models"].as_u64().is_some_and(|count| count > 0));
            assert_eq!(report["inferenceCalls"], 2);
            assert_eq!(report["completion"]["segments"], 2);
            assert_eq!(report["completion"]["finished"], true);
            assert_eq!(report["firstText"], true);
            assert_eq!(report["cancelObserved"], true);
        }
        _ => panic!("unexpected Cursor diagnostic result: {report}"),
    }
    assert!(report["cursorVersion"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    assert_eq!(report["localProxyConfigured"], true);
    assert_eq!(report["noProxyPreserved"], true);
    assert_eq!(report["proxyManagedByRust"], true);
    assert!(proxy.contacts() > 0);
    println!("{}", serde_json::to_string_pretty(&report).unwrap());

    profile.assert_restored();
    let restored = settings(&profile);
    for (key, value) in &original {
        assert_eq!(restored.get(key), Some(value), "original setting {key}");
    }
}
