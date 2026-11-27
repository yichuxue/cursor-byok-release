//! Runs one long-lived, sandboxed Deno process per active plugin.
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin},
    sync::{mpsc, Mutex},
};
use tokio_util::sync::CancellationToken;

use super::{
    catalog::PluginEntry,
    definition::{file_url, PluginDefinitionLoader},
    origin,
    protocol::{HostMessage, WorkerMessage},
};
use crate::{provider::CallRecorder, store::Store, Error, Result};

const INVOCATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_NETWORK_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;

/// 一次流式调用的输出:零或多个事件,然后恰好一个最终结果。
#[derive(Debug)]
pub enum WorkerStreamItem {
    Event(serde_json::Value),
    Result(Result<serde_json::Value>),
}

type Pending = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<WorkerStreamItem>>>>;
type StreamLines = Arc<Mutex<mpsc::Receiver<Result<String>>>>;

#[derive(Clone)]
pub struct PluginWorker {
    inner: Arc<PluginWorkerInner>,
}

struct PluginWorkerInner {
    plugin_id: String,
    executable: PathBuf,
    directory: PathBuf,
    entry: PathBuf,
    loader: PluginDefinitionLoader,
    host: HostContext,
    process: Mutex<Option<WorkerProcess>>,
    pending: Pending,
    activity_generation: AtomicU64,
}

struct WorkerProcess {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    /// Set when the host stops this process on purpose. Its reader then leaves
    /// the pending map alone: by the time the process exits, the entries in it
    /// may belong to a worker started in its place.
    retired: Arc<AtomicBool>,
}

struct InvocationState {
    cancellation: CancellationToken,
    recorder: Option<CallRecorder>,
    recorder_claimed: AtomicBool,
    allowed_origins: HashSet<String>,
}

impl InvocationState {
    fn claim_recorder(&self) -> Option<CallRecorder> {
        self.recorder.as_ref().and_then(|recorder| {
            self.recorder_claimed
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .ok()
                .map(|_| recorder.clone())
        })
    }
}

#[derive(Clone)]
struct HostContext {
    plugin_id: String,
    network_hosts: Arc<HashSet<String>>,
    resource_origin: bool,
    store: Store,
    invocations: Arc<Mutex<HashMap<String, Arc<InvocationState>>>>,
    streams: Arc<Mutex<HashMap<String, StreamLines>>>,
}

impl PluginWorker {
    pub fn new(
        plugin: &PluginEntry,
        executable: PathBuf,
        loader: PluginDefinitionLoader,
        store: Store,
    ) -> Self {
        let plugin_id = plugin.manifest.id.clone();
        Self {
            inner: Arc::new(PluginWorkerInner {
                host: HostContext {
                    plugin_id: plugin_id.clone(),
                    network_hosts: Arc::new(
                        plugin
                            .manifest
                            .permissions
                            .network
                            .iter()
                            .map(|host| host.to_ascii_lowercase())
                            .collect(),
                    ),
                    resource_origin: plugin.manifest.permissions.resource_origin,
                    store,
                    invocations: Arc::new(Mutex::new(HashMap::new())),
                    streams: Arc::new(Mutex::new(HashMap::new())),
                },
                plugin_id,
                executable,
                directory: plugin.directory.clone(),
                entry: plugin.entry.clone(),
                loader,
                process: Mutex::new(None),
                pending: Arc::new(Mutex::new(HashMap::new())),
                activity_generation: AtomicU64::new(0),
            }),
        }
    }

    /// 一元调用:忽略事件,等待最终结果,受统一超时约束。
    pub async fn invoke(
        &self,
        method: &str,
        params: serde_json::Value,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value> {
        self.invoke_with_origins(method, params, cancellation, HashSet::new())
            .await
    }

    pub async fn invoke_with_origins(
        &self,
        method: &str,
        params: serde_json::Value,
        cancellation: CancellationToken,
        allowed_origins: HashSet<String>,
    ) -> Result<serde_json::Value> {
        let mut items = self
            .invoke_streaming_with_origins(method, params, cancellation, None, allowed_origins)
            .await?;
        let result = tokio::time::timeout(INVOCATION_TIMEOUT, async {
            while let Some(item) = items.recv().await {
                if let WorkerStreamItem::Result(result) = item {
                    return result;
                }
            }
            Err(Error::Provider(format!(
                "plugin '{}' worker stopped",
                self.inner.plugin_id
            )))
        })
        .await;
        match result {
            Ok(result) => result,
            Err(_) => Err(Error::Provider(format!(
                "plugin '{}' invocation timed out",
                self.inner.plugin_id
            ))),
        }
    }

    /// 流式调用:事件按序转发,最终以恰好一个 Result 收尾。
    /// 取消通过传入的令牌传播到 Worker 与其挂起的宿主网络请求。
    pub async fn invoke_streaming_with_origins(
        &self,
        method: &str,
        params: serde_json::Value,
        cancellation: CancellationToken,
        recorder: Option<CallRecorder>,
        allowed_origins: HashSet<String>,
    ) -> Result<mpsc::UnboundedReceiver<WorkerStreamItem>> {
        let id = uuid::Uuid::new_v4().to_string();
        self.inner
            .activity_generation
            .fetch_add(1, Ordering::AcqRel);
        let request_cancellation = CancellationToken::new();
        self.inner.host.invocations.lock().await.insert(
            id.clone(),
            Arc::new(InvocationState {
                cancellation: request_cancellation.clone(),
                recorder,
                recorder_claimed: AtomicBool::new(false),
                allowed_origins,
            }),
        );
        let (sender, receiver) = mpsc::unbounded_channel();
        self.inner
            .pending
            .lock()
            .await
            .insert(id.clone(), sender.clone());
        let send_result = async {
            let stdin = self.stdin().await?;
            write_message(
                &stdin,
                &HostMessage::Request {
                    id: &id,
                    method,
                    params: &params,
                },
            )
            .await
        }
        .await;
        if let Err(error) = send_result {
            self.cleanup(&id).await;
            return Err(error);
        }

        // 取消监视:通知 Worker,同时中止该请求挂起的宿主网络调用。
        let inner = self.inner.clone();
        let request_id = id.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = cancellation.cancelled() => {
                    request_cancellation.cancel();
                    if let Some(process) = inner.process.lock().await.as_ref() {
                        let _ = write_message(&process.stdin, &HostMessage::Cancel { id: &request_id }).await;
                    }
                    let _ = sender.send(WorkerStreamItem::Result(Err(Error::Cancelled)));
                    inner.pending.lock().await.remove(&request_id);
                    inner.host.invocations.lock().await.remove(&request_id);
                    schedule_idle_reap(inner);
                }
                _ = sender.closed() => {
                    inner.host.invocations.lock().await.remove(&request_id);
                    schedule_idle_reap(inner);
                }
            }
        });
        Ok(receiver)
    }

    pub async fn stop(&self) {
        self.inner
            .activity_generation
            .fetch_add(1, Ordering::AcqRel);
        if let Some(mut process) = self.inner.process.lock().await.take() {
            process.retired.store(true, Ordering::Release);
            let _ = process.child.kill().await;
        }
        fail_pending(&self.inner.pending, "plugin worker stopped").await;
    }

    async fn cleanup(&self, id: &str) {
        self.inner.pending.lock().await.remove(id);
        self.inner.host.invocations.lock().await.remove(id);
        schedule_idle_reap(self.inner.clone());
    }

    async fn stdin(&self) -> Result<Arc<Mutex<ChildStdin>>> {
        let mut process = self.inner.process.lock().await;
        let dead = match process.as_mut() {
            Some(current) => current
                .child
                .try_wait()
                .map_err(|error| {
                    Error::Config(format!("cannot check plugin worker status: {error}"))
                })?
                .is_some(),
            None => true,
        };
        if dead {
            *process = Some(self.spawn().await?);
        }
        Ok(process
            .as_ref()
            .expect("plugin worker was started")
            .stdin
            .clone())
    }

    async fn spawn(&self) -> Result<WorkerProcess> {
        let entry_url = file_url(&self.inner.entry)?;
        let mut command = tokio::process::Command::new(&self.inner.executable);
        super::detach_console(&mut command);
        command
            .arg("run")
            .arg("--quiet")
            .arg("--no-config")
            .arg("--no-lock")
            .arg("--no-npm")
            .arg("--no-remote")
            .arg("--no-prompt")
            .arg(format!("--allow-read={}", self.inner.directory.display()))
            .arg(format!(
                "--allow-read={}",
                self.inner.loader.sdk_dir().display()
            ))
            .arg(format!(
                "--import-map={}",
                self.inner.loader.import_map().display()
            ))
            .arg(self.inner.loader.worker_path())
            .arg(entry_url.as_str())
            .env("DENO_DIR", self.inner.loader.deno_dir())
            .env("DENO_NO_UPDATE_CHECK", "1")
            .current_dir(&self.inner.directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            Error::Config(format!(
                "cannot start plugin worker {}: {error}",
                self.inner.executable.display()
            ))
        })?;
        let stdin =
            Arc::new(Mutex::new(child.stdin.take().ok_or_else(|| {
                Error::Config("cannot open plugin worker stdin".into())
            })?));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Config("cannot open plugin worker stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Config("cannot open plugin worker stderr".into()))?;
        let retired = Arc::new(AtomicBool::new(false));
        spawn_stdout_reader(
            self.inner.plugin_id.clone(),
            stdout,
            stdin.clone(),
            self.inner.pending.clone(),
            self.inner.host.clone(),
            retired.clone(),
        );
        spawn_stderr_reader(self.inner.plugin_id.clone(), stderr);
        schedule_idle_reap(self.inner.clone());
        Ok(WorkerProcess {
            child,
            stdin,
            retired,
        })
    }
}

/// Reaps the worker once it has seen no activity for [`WORKER_IDLE_TIMEOUT`].
fn schedule_idle_reap(inner: Arc<PluginWorkerInner>) {
    let generation = inner
        .activity_generation
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    tokio::spawn(async move {
        tokio::time::sleep(WORKER_IDLE_TIMEOUT).await;
        // Any newer activity schedules its own check.
        if inner.activity_generation.load(Ordering::Acquire) != generation {
            return;
        }
        let mut process = inner.process.lock().await;
        if inner.activity_generation.load(Ordering::Acquire) != generation || process.is_none() {
            return;
        }
        if !inner.pending.lock().await.is_empty()
            || !inner.host.invocations.lock().await.is_empty()
            || !inner.host.streams.lock().await.is_empty()
        {
            drop(process);
            // Work is still in flight. Its completion may go unnoticed: a caller that
            // gave up drops its receiver, so no later event would schedule a reap.
            schedule_idle_reap(inner);
            return;
        }
        if let Some(mut running) = process.take() {
            running.retired.store(true, Ordering::Release);
            tracing::debug!(plugin = %inner.plugin_id, "stopping idle plugin worker");
            let _ = running.child.kill().await;
        }
    });
}

fn spawn_stdout_reader(
    plugin_id: String,
    stdout: impl AsyncRead + Unpin + Send + 'static,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
    host: HostContext,
    retired: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message = match serde_json::from_str::<WorkerMessage>(&line) {
                Ok(message) => message,
                Err(error) => {
                    tracing::warn!(plugin = %plugin_id, %error, "plugin worker wrote an invalid message");
                    continue;
                }
            };
            match message {
                WorkerMessage::Result { id, result, error } => {
                    if let Some(sender) = pending.lock().await.remove(&id) {
                        let value = match error {
                            Some(error) => {
                                Err(Error::Provider(format!("plugin '{plugin_id}': {error}")))
                            }
                            None => Ok(result),
                        };
                        let _ = sender.send(WorkerStreamItem::Result(value));
                    }
                }
                WorkerMessage::Event { id, event } => {
                    if let Some(sender) = pending.lock().await.get(&id) {
                        let _ = sender.send(WorkerStreamItem::Event(event));
                    }
                }
                WorkerMessage::HostCall {
                    id,
                    request_id,
                    method,
                    params,
                } => {
                    let host = host.clone();
                    let stdin = stdin.clone();
                    tokio::spawn(async move {
                        let result = host.call(&request_id, &method, params).await;
                        match result {
                            Ok(result) => {
                                let _ = write_message(
                                    &stdin,
                                    &HostMessage::HostResult {
                                        id: &id,
                                        result: &result,
                                    },
                                )
                                .await;
                            }
                            Err(error) => {
                                let text = error.to_string();
                                let _ = write_message(
                                    &stdin,
                                    &HostMessage::HostError {
                                        id: &id,
                                        error: &text,
                                    },
                                )
                                .await;
                            }
                        }
                    });
                }
            }
        }
        if !retired.load(Ordering::Acquire) {
            fail_pending(&pending, &format!("plugin '{plugin_id}' worker exited")).await;
        }
    });
}

fn spawn_stderr_reader(plugin_id: String, stderr: tokio::process::ChildStderr) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::warn!(plugin = %plugin_id, message = %line, "plugin worker stderr");
        }
    });
}

async fn write_message(stdin: &Arc<Mutex<ChildStdin>>, message: &HostMessage<'_>) -> Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    let mut stdin = stdin.lock().await;
    stdin
        .write_all(&bytes)
        .await
        .map_err(|error| Error::Config(format!("cannot write to plugin worker: {error}")))?;
    stdin
        .flush()
        .await
        .map_err(|error| Error::Config(format!("cannot flush plugin worker stdin: {error}")))?;
    Ok(())
}

async fn fail_pending(pending: &Pending, message: &str) {
    for (_, sender) in std::mem::take(&mut *pending.lock().await) {
        let _ = sender.send(WorkerStreamItem::Result(Err(Error::Provider(
            message.into(),
        ))));
    }
}

fn recorded_network_request(
    params: &serde_json::Value,
) -> Result<(serde_json::Value, serde_json::Value)> {
    let mut recorded_headers = serde_json::Map::new();
    if let Some(headers) = params.get("headers").and_then(serde_json::Value::as_object) {
        for (name, value) in headers {
            let value = value.as_str().ok_or_else(|| {
                Error::Config(format!("plugin HTTP header '{name}' must be a string"))
            })?;
            if !crate::model::is_sensitive_header(name) {
                recorded_headers.insert(name.clone(), value.into());
            }
        }
    }
    let body = params
        .get("body")
        .and_then(serde_json::Value::as_str)
        .map(|body| serde_json::from_str(body).unwrap_or_else(|_| body.into()))
        .unwrap_or(serde_json::Value::Null);
    Ok((serde_json::Value::Object(recorded_headers), body))
}

impl HostContext {
    async fn call(
        &self,
        request_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        match method {
            "network.fetch" => self.fetch(request_id, params).await,
            "network.stream.open" => self.stream_open(request_id, params).await,
            "network.stream.read" => self.stream_read(params).await,
            "network.stream.close" => {
                self.streams
                    .lock()
                    .await
                    .remove(required_string(&params, "streamId")?);
                Ok(serde_json::Value::Null)
            }
            _ => Err(Error::Protocol(format!(
                "unsupported plugin host method: {method}"
            ))),
        }
    }

    async fn request(
        &self,
        request_id: &str,
        params: &serde_json::Value,
    ) -> Result<(
        reqwest::RequestBuilder,
        CancellationToken,
        Option<CallRecorder>,
    )> {
        let raw_url = required_string(params, "url")?;
        let url = url::Url::parse(raw_url)
            .map_err(|error| Error::Config(format!("invalid plugin network URL: {error}")))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Error::Config(
                "plugin network URL must not contain credentials".into(),
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| Error::Config("plugin network URL has no host".into()))?
            .to_ascii_lowercase();
        let origin = origin::request_origin(&url)?;
        let invocation = self.invocations.lock().await.get(request_id).cloned();
        let allowed_origin = invocation
            .as_ref()
            .is_some_and(|state| state.allowed_origins.contains(&origin));
        let allowed_static_host = url.scheme() == "https" && self.network_hosts.contains(&host);
        if !allowed_static_host && !(self.resource_origin && allowed_origin) {
            if url.scheme() != "https" && !self.resource_origin {
                return Err(Error::Config(
                    "plugin network URL must be HTTPS without credentials".into(),
                ));
            }
            return Err(Error::Config(format!(
                "plugin '{}' cannot access host '{host}'",
                self.plugin_id
            )));
        }
        let method = params
            .get("method")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("GET")
            .parse::<reqwest::Method>()
            .map_err(|error| Error::Config(format!("invalid plugin HTTP method: {error}")))?;
        let client = crate::network::client_builder(&self.store)
            .await?
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(30))
            .build()?;
        let mut request = client.request(method, url);
        if let Some(headers) = params.get("headers").and_then(serde_json::Value::as_object) {
            for (name, value) in headers {
                let value = value.as_str().ok_or_else(|| {
                    Error::Config(format!("plugin HTTP header '{name}' must be a string"))
                })?;
                request = request.header(name, value);
            }
        }
        if let Some(body) = params.get("body").and_then(serde_json::Value::as_str) {
            request = request.body(body.to_owned());
        }
        let cancellation = invocation
            .as_ref()
            .map(|state| state.cancellation.clone())
            .unwrap_or_default();
        let recorder = invocation.and_then(|state| state.claim_recorder());
        if let Some(recorder) = &recorder {
            let (headers, body) = recorded_network_request(params)?;
            recorder.request(headers, &body).await?;
        }
        Ok((request, cancellation, recorder))
    }

    async fn fetch(
        &self,
        request_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let (request, cancellation, recorder) = self.request(request_id, &params).await?;
        let request = request.timeout(Duration::from_secs(60));
        let response = tokio::select! {
            _ = cancellation.cancelled() => return Err(Error::Cancelled),
            response = request.send() => response?,
        };
        let status = response.status().as_u16();
        if let Some(recorder) = &recorder {
            recorder.response_headers(status).await?;
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_NETWORK_RESPONSE_BYTES)
        {
            return Err(Error::Provider(
                "plugin network response is larger than allowed".into(),
            ));
        }
        let headers = header_map(&response);
        let body = tokio::select! {
            _ = cancellation.cancelled() => return Err(Error::Cancelled),
            body = response.bytes() => body?,
        };
        if body.len() as u64 > MAX_NETWORK_RESPONSE_BYTES {
            return Err(Error::Provider(
                "plugin network response is larger than allowed".into(),
            ));
        }
        if let Some(recorder) = &recorder {
            recorder.response_chunk(&body).await?;
        }
        Ok(
            serde_json::json!({ "status": status, "headers": headers, "body": String::from_utf8_lossy(&body) }),
        )
    }

    /// 打开流式响应:立即返回状态与响应头,响应体按行经 stream.read 拉取。
    async fn stream_open(
        &self,
        request_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let (request, cancellation, recorder) = self.request(request_id, &params).await?;
        let response = tokio::select! {
            _ = cancellation.cancelled() => return Err(Error::Cancelled),
            response = request.send() => response?,
        };
        let status = response.status().as_u16();
        if let Some(recorder) = &recorder {
            recorder.response_headers(status).await?;
        }
        let headers = header_map(&response);
        let (sender, receiver) = mpsc::channel::<Result<String>>(256);
        tokio::spawn(async move {
            use futures_util::StreamExt;
            let mut body = response.bytes_stream();
            let mut buffered = Vec::<u8>::new();
            let mut total = 0_u64;
            loop {
                let chunk = tokio::select! {
                    _ = cancellation.cancelled() => {
                        let _ = sender.send(Err(Error::Cancelled)).await;
                        return;
                    }
                    chunk = body.next() => chunk,
                };
                let Some(chunk) = chunk else { break };
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = sender.send(Err(Error::from(error))).await;
                        return;
                    }
                };
                total += chunk.len() as u64;
                if total > MAX_STREAM_BYTES {
                    let _ = sender
                        .send(Err(Error::Provider(
                            "plugin network stream is larger than allowed".into(),
                        )))
                        .await;
                    return;
                }
                if let Some(recorder) = &recorder {
                    if let Err(error) = recorder.response_chunk(&chunk).await {
                        let _ = sender.send(Err(error)).await;
                        return;
                    }
                }
                buffered.extend_from_slice(&chunk);
                while let Some(position) = buffered.iter().position(|byte| *byte == b'\n') {
                    let mut line = buffered.drain(..=position).collect::<Vec<u8>>();
                    line.pop();
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    if sender
                        .send(Ok(String::from_utf8_lossy(&line).into_owned()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            if !buffered.is_empty() {
                let _ = sender
                    .send(Ok(String::from_utf8_lossy(&buffered).into_owned()))
                    .await;
            }
        });
        let stream_id = uuid::Uuid::new_v4().to_string();
        self.streams
            .lock()
            .await
            .insert(stream_id.clone(), Arc::new(Mutex::new(receiver)));
        Ok(serde_json::json!({
            "streamId": stream_id,
            "status": status,
            "headers": headers,
        }))
    }

    async fn stream_read(&self, params: serde_json::Value) -> Result<serde_json::Value> {
        let stream_id = required_string(&params, "streamId")?;
        let lines_handle = self
            .streams
            .lock()
            .await
            .get(stream_id)
            .cloned()
            .ok_or_else(|| Error::Protocol(format!("unknown plugin stream: {stream_id}")))?;
        let mut receiver = lines_handle.lock().await;
        let mut lines = Vec::new();
        match receiver.recv().await {
            Some(Ok(line)) => lines.push(line),
            Some(Err(error)) => {
                drop(receiver);
                self.streams.lock().await.remove(stream_id);
                return Err(error);
            }
            None => {
                drop(receiver);
                self.streams.lock().await.remove(stream_id);
                return Ok(serde_json::json!({ "lines": [], "done": true }));
            }
        }
        // 把已就绪的行一并带走,减少往返。
        while lines.len() < 256 {
            match receiver.try_recv() {
                Ok(Ok(line)) => lines.push(line),
                Ok(Err(error)) => {
                    drop(receiver);
                    self.streams.lock().await.remove(stream_id);
                    return Err(error);
                }
                Err(_) => break,
            }
        }
        Ok(serde_json::json!({ "lines": lines, "done": false }))
    }
}

fn header_map(response: &reqwest::Response) -> std::collections::BTreeMap<String, String> {
    response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect()
}

fn required_string<'a>(params: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    params
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| Error::Protocol(format!("plugin host call requires string '{key}'")))
}

#[cfg(test)]
mod tests {
    use crate::{
        model::{NewLlmCall, ProviderType},
        provider::{CallRecorder, FinishReason},
        store::Store,
    };

    use super::*;

    async fn recorder(detailed: bool, call_id: &str) -> (tempfile::TempDir, Store, CallRecorder) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        store.set_detailed_logging(detailed).await.unwrap();
        let recorder = CallRecorder::start(
            store.clone(),
            NewLlmCall {
                call_id: call_id.into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: "plugin:test/provider/model".into(),
                provider_type: ProviderType::Plugin,
                provider_url: "plugin://test/provider".into(),
                request_type: ProviderType::Plugin,
                request_url: "plugin://test/provider".into(),
                model_id: "model".into(),
                display_name: "Model".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        )
        .await
        .unwrap();
        (directory, store, recorder)
    }

    fn network_params() -> serde_json::Value {
        serde_json::json!({
            "url": "https://example.com/v1/responses",
            "method": "POST",
            "headers": {
                "Authorization": "Bearer secret",
                "X-Api-Key": "secret-key",
                "Cookie": "session=secret",
                "content-type": "application/json",
                "x-client-request-id": "request-1"
            },
            "body": "{\"model\":\"test\",\"stream\":true}"
        })
    }

    async fn host_with_recorder(store: Store, recorder: CallRecorder) -> HostContext {
        let invocations = Arc::new(Mutex::new(HashMap::new()));
        invocations.lock().await.insert(
            "invocation".into(),
            Arc::new(InvocationState {
                cancellation: CancellationToken::new(),
                recorder: Some(recorder),
                recorder_claimed: AtomicBool::new(false),
                allowed_origins: HashSet::new(),
            }),
        );
        HostContext {
            plugin_id: "test".into(),
            network_hosts: Arc::new(HashSet::from(["example.com".into()])),
            resource_origin: false,
            store,
            invocations,
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[test]
    fn recorded_plugin_request_omits_sensitive_headers() {
        let (headers, body) = recorded_network_request(&network_params()).unwrap();

        assert_eq!(
            headers,
            serde_json::json!({
                "content-type": "application/json",
                "x-client-request-id": "request-1"
            })
        );
        assert_eq!(body, serde_json::json!({ "model": "test", "stream": true }));
    }

    #[tokio::test]
    async fn detailed_plugin_network_recording_persists_request_and_raw_response() {
        let (_directory, store, recorder) = recorder(true, "detailed-plugin").await;
        let host = host_with_recorder(store.clone(), recorder.clone()).await;
        let params = network_params();
        let (_, _, first_recorder) = host.request("invocation", &params).await.unwrap();
        let (_, _, second_recorder) = host.request("invocation", &params).await.unwrap();
        let (_, body) = recorded_network_request(&params).unwrap();

        assert!(first_recorder.is_some());
        assert!(second_recorder.is_none());
        recorder.response_headers(200).await.unwrap();
        recorder
            .response_chunk(b"data: {\"type\":\"response.created\"}\n\n")
            .await
            .unwrap();
        recorder.response_chunk(b"data: [DONE]\n\n").await.unwrap();
        recorder.completed(FinishReason::Stop).await.unwrap();

        let request = store
            .llm_call_request("detailed-plugin")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            request.headers,
            serde_json::json!({
                "content-type": "application/json",
                "x-client-request-id": "request-1"
            })
        );
        assert_eq!(request.body, body);
        let chunks = store.llm_call_chunks("detailed-plugin").await.unwrap();
        let expected_response = "data: {\"type\":\"response.created\"}\n\ndata: [DONE]\n\n";
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.data.as_str())
                .collect::<String>(),
            expected_response
        );
        let summary = store.llm_call("detailed-plugin").await.unwrap().unwrap();
        assert_eq!(summary.http_status, Some(200));
        assert_eq!(summary.stream_event_count, 2);
        assert_eq!(summary.response_bytes, expected_response.len() as i64);
        assert!(summary.detailed);
    }

    #[tokio::test]
    async fn standard_plugin_network_recording_keeps_metrics_without_payloads() {
        let (_directory, store, recorder) = recorder(false, "standard-plugin").await;
        let host = host_with_recorder(store.clone(), recorder.clone()).await;
        let params = network_params();
        let (_, body) = recorded_network_request(&params).unwrap();
        let request_bytes = serde_json::to_string(&body).unwrap().len() as i64;
        let response = b"data: [DONE]\n\n";

        let (_, _, observed) = host.request("invocation", &params).await.unwrap();
        assert!(observed.is_some());
        recorder.response_headers(204).await.unwrap();
        recorder.response_chunk(response).await.unwrap();
        recorder.completed(FinishReason::Stop).await.unwrap();

        assert!(store
            .llm_call_request("standard-plugin")
            .await
            .unwrap()
            .is_none());
        assert!(store
            .llm_call_chunks("standard-plugin")
            .await
            .unwrap()
            .is_empty());
        let summary = store.llm_call("standard-plugin").await.unwrap().unwrap();
        assert_eq!(summary.http_status, Some(204));
        assert_eq!(summary.request_bytes, Some(request_bytes));
        assert_eq!(summary.response_bytes, response.len() as i64);
        assert_eq!(summary.stream_event_count, 1);
        assert!(!summary.detailed);
    }

    async fn host_for_network(
        resource_origin: bool,
        allowed_origins: HashSet<String>,
    ) -> (tempfile::TempDir, HostContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let invocations = Arc::new(Mutex::new(HashMap::new()));
        invocations.lock().await.insert(
            "invocation".into(),
            Arc::new(InvocationState {
                cancellation: CancellationToken::new(),
                recorder: None,
                recorder_claimed: AtomicBool::new(false),
                allowed_origins,
            }),
        );
        (
            directory,
            HostContext {
                plugin_id: "test".into(),
                network_hosts: Arc::new(HashSet::from(["example.com".into()])),
                resource_origin,
                store,
                invocations,
                streams: Arc::new(Mutex::new(HashMap::new())),
            },
        )
    }

    #[tokio::test]
    async fn resource_origin_allows_bound_http_and_rejects_others() {
        let (_directory, host) =
            host_for_network(true, HashSet::from(["http://192.168.1.2:3425".into()])).await;
        let _ = host
            .request(
                "invocation",
                &serde_json::json!({ "url": "http://192.168.1.2:3425/v1/models" }),
            )
            .await
            .unwrap();

        let error = match host
            .request(
                "invocation",
                &serde_json::json!({ "url": "http://10.0.0.2:3425/v1/models" }),
            )
            .await
        {
            Ok(_) => panic!("expected host to reject unbound origin"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cannot access host"));
    }

    fn test_host(store: Store) -> HostContext {
        HostContext {
            plugin_id: "test".into(),
            network_hosts: Arc::new(HashSet::new()),
            resource_origin: false,
            store,
            invocations: Arc::new(Mutex::new(HashMap::new())),
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Connects a store and then pauses the clock, so the five-minute idle
    /// timeout passes without waiting. Pausing has to come after connecting:
    /// sqlx acquires connections under a wall-clock timeout.
    #[cfg(unix)]
    async fn paused_store(root: &std::path::Path) -> Store {
        let store = Store::connect(&format!("sqlite://{}", root.join("test.db").display()))
            .await
            .unwrap();
        tokio::time::pause();
        store
    }

    /// A worker whose process is a plain `sleep`: the reaper only looks at the
    /// process slot and the request maps, never at what the process runs.
    #[cfg(unix)]
    async fn worker_with_process(
        root: &std::path::Path,
    ) -> (Arc<PluginWorkerInner>, Arc<AtomicBool>) {
        let store = paused_store(root).await;
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let retired = Arc::new(AtomicBool::new(false));
        let inner = Arc::new(PluginWorkerInner {
            host: test_host(store),
            plugin_id: "test".into(),
            executable: PathBuf::new(),
            directory: root.to_path_buf(),
            entry: PathBuf::new(),
            loader: PluginDefinitionLoader::for_test(root).unwrap(),
            process: Mutex::new(Some(WorkerProcess {
                stdin: Arc::new(Mutex::new(child.stdin.take().unwrap())),
                child,
                retired: retired.clone(),
            })),
            pending: Arc::new(Mutex::new(HashMap::new())),
            activity_generation: AtomicU64::new(0),
        });
        schedule_idle_reap(inner.clone());
        (inner, retired)
    }

    /// The stdin half a reader needs for host replies; nothing is ever written.
    #[cfg(unix)]
    fn parked_stdin() -> Arc<Mutex<ChildStdin>> {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Arc::new(Mutex::new(child.stdin.take().unwrap()))
    }

    /// Reads a worker's stdout until it closes. The pending entry stands in for a
    /// request that arrived while the process was being stopped.
    #[cfg(unix)]
    async fn reader_until_exit(
        retired: bool,
    ) -> (Pending, mpsc::UnboundedReceiver<WorkerStreamItem>) {
        let directory = tempfile::tempdir().unwrap();
        let store = paused_store(directory.path()).await;
        let (worker_output, stdout) = tokio::io::duplex(64);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (sender, receiver) = mpsc::unbounded_channel();
        pending.lock().await.insert("newer".into(), sender);
        spawn_stdout_reader(
            "test".into(),
            stdout,
            parked_stdin(),
            pending.clone(),
            test_host(store),
            Arc::new(AtomicBool::new(retired)),
        );
        drop(worker_output);
        (pending, receiver)
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn an_idle_worker_is_stopped_after_the_timeout() {
        let directory = tempfile::tempdir().unwrap();
        let (inner, retired) = worker_with_process(directory.path()).await;
        assert!(!retired.load(Ordering::Acquire));

        tokio::time::sleep(WORKER_IDLE_TIMEOUT + Duration::from_secs(1)).await;

        assert!(retired.load(Ordering::Acquire));
        assert!(inner.process.lock().await.is_none());
    }

    /// A caller that gave up on a request is not there to report when the request
    /// completes, so the reaper has to look again on its own.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_worker_with_work_in_flight_is_stopped_once_it_goes_idle() {
        let directory = tempfile::tempdir().unwrap();
        let (inner, retired) = worker_with_process(directory.path()).await;
        let (sender, _receiver) = mpsc::unbounded_channel();
        inner
            .pending
            .lock()
            .await
            .insert("abandoned".into(), sender);

        tokio::time::sleep(2 * WORKER_IDLE_TIMEOUT + Duration::from_secs(1)).await;
        assert!(!retired.load(Ordering::Acquire));

        inner.pending.lock().await.remove("abandoned");
        tokio::time::sleep(2 * WORKER_IDLE_TIMEOUT).await;

        assert!(retired.load(Ordering::Acquire));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn newer_activity_cancels_a_scheduled_reap() {
        let directory = tempfile::tempdir().unwrap();
        let (inner, retired) = worker_with_process(directory.path()).await;

        tokio::time::sleep(WORKER_IDLE_TIMEOUT - Duration::from_secs(1)).await;
        inner.activity_generation.fetch_add(1, Ordering::AcqRel);
        tokio::time::sleep(2 * WORKER_IDLE_TIMEOUT).await;

        assert!(!retired.load(Ordering::Acquire));
        assert!(inner.process.lock().await.is_some());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn the_reader_of_a_stopped_worker_leaves_newer_requests_pending() {
        let (pending, mut receiver) = reader_until_exit(true).await;
        // The paused clock only moves once the reader has nothing left to do.
        tokio::time::sleep(Duration::from_secs(1)).await;

        assert!(pending.lock().await.contains_key("newer"));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn the_reader_of_a_crashed_worker_fails_its_requests() {
        let (pending, mut receiver) = reader_until_exit(false).await;

        match receiver.recv().await {
            Some(WorkerStreamItem::Result(Err(error))) => {
                assert!(error.to_string().contains("worker exited"))
            }
            other => panic!("expected the request to fail, got {other:?}"),
        }
        assert!(pending.lock().await.is_empty());
    }

    #[tokio::test]
    async fn static_allowlist_still_requires_https() {
        let (_directory, host) = host_for_network(false, HashSet::new()).await;
        let _ = host.request("invocation", &network_params()).await.unwrap();
        let error = match host
            .request(
                "invocation",
                &serde_json::json!({ "url": "http://example.com/v1/models" }),
            )
            .await
        {
            Ok(_) => panic!("expected host to reject HTTP static hosts"),
            Err(error) => error,
        };
        assert!(error
            .to_string()
            .contains("plugin network URL must be HTTPS without credentials"));
    }
}
