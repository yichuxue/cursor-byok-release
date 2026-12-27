//! Axum handlers for Cursor's local knowledge-base RPCs.

use axum::{
    body::{Body, Bytes},
    extract::Extension,
    http::{HeaderValue, Method, Request, Response, header},
};
use prost::Message;

use crate::{
    Result,
    backend::proxy::{self, CursorProxy},
    loop_service::{JournalEntry, JournalOp, KnowledgeService, RuleRecord, RuleStore},
    protocol,
};

const LOCAL_ID_PREFIX: &str = "local-";

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseAddRequest {
    #[prost(string, tag = "1")]
    knowledge: String,
    #[prost(string, tag = "2")]
    title: String,
    #[prost(string, tag = "3")]
    git_origin: String,
    #[prost(string, optional, tag = "4")]
    composer_id: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseAddResponse {
    #[prost(bool, tag = "1")]
    success: bool,
    #[prost(string, tag = "2")]
    id: String,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseListRequest {
    #[prost(int32, optional, tag = "1")]
    limit: Option<i32>,
    #[prost(string, optional, tag = "2")]
    git_origin: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseListResponse {
    #[prost(bool, tag = "1")]
    success: bool,
    #[prost(message, repeated, tag = "2")]
    all_results: Vec<KnowledgeBaseListItem>,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseListItem {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    knowledge: String,
    #[prost(string, tag = "3")]
    title: String,
    #[prost(string, tag = "4")]
    created_at: String,
    #[prost(bool, tag = "5")]
    is_generated: bool,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseUpdateRequest {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    knowledge: String,
    #[prost(string, tag = "3")]
    title: String,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseUpdateResponse {
    #[prost(bool, tag = "1")]
    success: bool,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseRemoveRequest {
    #[prost(string, tag = "1")]
    id: String,
}

#[derive(Clone, PartialEq, Message)]
struct KnowledgeBaseRemoveResponse {
    #[prost(bool, tag = "1")]
    success: bool,
}

/// Tries upstream after replaying all pending local changes. A missing response
/// means the caller should serve or persist locally without consuming journal.
async fn replay(
    proxy: &CursorProxy,
    headers: &axum::http::HeaderMap,
    service: &KnowledgeService,
) -> Result<bool> {
    while let Some(entry) = service.run(|store| Ok(store.journal_front())).await? {
        if !replay_entry(proxy, headers, service, &entry).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn replay_entry(
    proxy: &CursorProxy,
    headers: &axum::http::HeaderMap,
    service: &KnowledgeService,
    entry: &JournalEntry,
) -> Result<bool> {
    let record = service
        .run({
            let id = entry.id.clone();
            move |store| store.get(&id)
        })
        .await?;
    if entry.op != JournalOp::Remove && record.is_none() {
        service.run(RuleStore::pop_journal).await?;
        return Ok(true);
    }
    let path = super::KNOWLEDGE_PATHS[match entry.op {
        JournalOp::Add => 0,
        JournalOp::Update => 2,
        JournalOp::Remove => 3,
    }];
    let body = match (entry.op, record) {
        (JournalOp::Add, Some(record)) => KnowledgeBaseAddRequest {
            knowledge: record.knowledge,
            title: record.title,
            git_origin: record.git_origin,
            composer_id: None,
        }
        .encode_to_vec(),
        (JournalOp::Update, Some(record)) => KnowledgeBaseUpdateRequest {
            id: record.id,
            knowledge: record.knowledge,
            title: record.title,
        }
        .encode_to_vec(),
        (JournalOp::Remove, _) => KnowledgeBaseRemoveRequest {
            id: entry.id.clone(),
        }
        .encode_to_vec(),
        _ => return Ok(false),
    };
    let Some(reply) = send(proxy, headers, path, body).await else {
        return Ok(false);
    };
    let (succeeded, upstream_id) = match entry.op {
        JournalOp::Add => {
            let reply = protocol::decode_unary::<KnowledgeBaseAddResponse>(&reply);
            match reply {
                Ok(reply) => (reply.success && !reply.id.is_empty(), Some(reply.id)),
                Err(_) => return Ok(false),
            }
        }
        JournalOp::Update => match protocol::decode_unary::<KnowledgeBaseUpdateResponse>(&reply) {
            Ok(reply) => (reply.success, None),
            Err(_) => return Ok(false),
        },
        JournalOp::Remove => match protocol::decode_unary::<KnowledgeBaseRemoveResponse>(&reply) {
            Ok(reply) => (reply.success, None),
            Err(_) => return Ok(false),
        },
    };
    if !succeeded {
        // The server answered but explicitly rejected the mutation. Keeping this
        // entry would block every later rule operation forever.
        tracing::warn!(id = %entry.id, "upstream rejected a replayed rule change; dropping it");
    }
    if entry.op == JournalOp::Add
        && let Some(upstream_id) = upstream_id.filter(|_| succeeded)
    {
        let old_id = entry.id.clone();
        service
            .run(move |store| store.promote(&old_id, &upstream_id))
            .await?;
    }
    service.run(RuleStore::pop_journal).await?;
    Ok(true)
}

/// Sends a journal entry using the current request's credentials and upstream
/// host, but replaces its path, content length and protobuf body.
async fn send(
    proxy: &CursorProxy,
    template: &axum::http::HeaderMap,
    path: &str,
    body: Vec<u8>,
) -> Option<Bytes> {
    let mut request = Request::new(Body::from(body));
    *request.method_mut() = Method::POST;
    *request.uri_mut() = path.parse().expect("knowledge-base paths are valid URIs");
    let mut headers = template.clone();
    headers.remove(header::CONTENT_LENGTH);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    *request.headers_mut() = headers;
    match proxy::forward_buffered(proxy, request).await {
        Ok(response) if response.status.is_success() => Some(response.body),
        Ok(response) => {
            tracing::warn!(path, status = %response.status, "rules journal replay rejected");
            None
        }
        Err(error) => {
            tracing::warn!(path, %error, "rules journal replay unavailable");
            None
        }
    }
}

fn mirror(records: Vec<KnowledgeBaseListItem>) -> Vec<RuleRecord> {
    records
        .into_iter()
        .map(|item| RuleRecord {
            id: item.id,
            knowledge: item.knowledge,
            title: item.title,
            created_at: item.created_at,
            is_generated: item.is_generated,
            git_origin: String::new(),
        })
        .collect()
}

/// Stores one rule under a fresh local id and answers with it.
pub async fn add(
    Extension(service): Extension<KnowledgeService>,
    Extension(upstream): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = super::buffered(request).await?;
    let message: KnowledgeBaseAddRequest = protocol::decode_unary(&body)?;
    let _transaction = service.lock().await;
    if replay(&upstream, &parts.headers, &service).await? {
        match proxy::forward_buffered(&upstream, Request::from_parts(parts, Body::from(body))).await
        {
            Ok(response) if response.status.is_success() => {
                if let Ok(reply) =
                    protocol::decode_unary::<KnowledgeBaseAddResponse>(&response.body)
                    && reply.success
                    && !reply.id.is_empty()
                {
                    service
                        .run(move |store| {
                            store.upsert(&RuleRecord {
                                id: reply.id,
                                knowledge: message.knowledge,
                                title: message.title,
                                created_at: now(),
                                is_generated: false,
                                git_origin: message.git_origin,
                            })
                        })
                        .await?;
                }
                return Ok(response.into_response());
            }
            Ok(response) => {
                tracing::warn!(status = %response.status, "rules upstream rejected add; storing locally");
            }
            Err(error) => {
                tracing::warn!(%error, "rules upstream unavailable for add; storing locally");
            }
        }
    }
    let id = format!("{LOCAL_ID_PREFIX}{}", uuid::Uuid::new_v4());
    service
        .run({
            let id = id.clone();
            move |store| {
                store.upsert(&RuleRecord {
                    id: id.clone(),
                    knowledge: message.knowledge,
                    title: message.title,
                    created_at: now(),
                    is_generated: false,
                    git_origin: message.git_origin,
                })?;
                store.record_add(&id)
            }
        })
        .await?;
    Ok(super::proto_response(&KnowledgeBaseAddResponse {
        success: true,
        id,
    }))
}

/// Lists stored rules newest first, filtered by git origin and truncated to the requested limit.
pub async fn list(
    Extension(service): Extension<KnowledgeService>,
    Extension(upstream): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = super::buffered(request).await?;
    let message: KnowledgeBaseListRequest = protocol::decode_unary(&body)?;
    let git_origin = message.git_origin.unwrap_or_default();
    let _transaction = service.lock().await;
    if replay(&upstream, &parts.headers, &service).await? {
        match proxy::forward_buffered(&upstream, Request::from_parts(parts, Body::from(body))).await
        {
            Ok(response) if response.status.is_success() => {
                if let Ok(reply) =
                    protocol::decode_unary::<KnowledgeBaseListResponse>(&response.body)
                    && reply.success
                    && git_origin.is_empty()
                {
                    // A filtered list is only a subset; replacing the mirror
                    // with it would incorrectly delete other repositories' rules.
                    service
                        .run(move |store| store.replace_all(&mirror(reply.all_results)))
                        .await?;
                }
                return Ok(response.into_response());
            }
            Ok(response) => {
                tracing::warn!(status = %response.status, "rules upstream rejected list; serving cache");
            }
            Err(error) => {
                tracing::warn!(%error, "rules upstream unavailable for list; serving cache");
            }
        }
    }
    let mut records = service.run(RuleStore::list).await?;
    if !git_origin.is_empty() {
        records.retain(|record| record.git_origin == git_origin);
    }
    if let Some(limit) = message.limit.filter(|limit| *limit >= 0) {
        // A limit that does not fit this platform's `usize` simply keeps every
        // record, which is what a limit larger than the list means.
        if let Ok(limit) = usize::try_from(limit) {
            records.truncate(limit);
        }
    }
    Ok(super::proto_response(&KnowledgeBaseListResponse {
        success: true,
        all_results: records
            .into_iter()
            .map(|record| KnowledgeBaseListItem {
                id: record.id,
                knowledge: record.knowledge,
                title: record.title,
                created_at: record.created_at,
                is_generated: record.is_generated,
            })
            .collect(),
    }))
}

/// Rewrites a rule's text and title; a missing id answers `success: false` rather than failing.
pub async fn update(
    Extension(service): Extension<KnowledgeService>,
    Extension(upstream): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = super::buffered(request).await?;
    let message: KnowledgeBaseUpdateRequest = protocol::decode_unary(&body)?;
    let _transaction = service.lock().await;
    if replay(&upstream, &parts.headers, &service).await? {
        match proxy::forward_buffered(&upstream, Request::from_parts(parts, Body::from(body))).await
        {
            Ok(response) if response.status.is_success() => {
                if let Ok(reply) =
                    protocol::decode_unary::<KnowledgeBaseUpdateResponse>(&response.body)
                    && reply.success
                {
                    let id = message.id.clone();
                    service
                        .run(move |store| {
                            let Some(mut record) = store.get(&id)? else {
                                return Ok(());
                            };
                            record.knowledge = message.knowledge;
                            record.title = message.title;
                            store.upsert(&record)
                        })
                        .await?;
                }
                return Ok(response.into_response());
            }
            Ok(response) => {
                tracing::warn!(status = %response.status, "rules upstream rejected update; storing locally");
            }
            Err(error) => {
                tracing::warn!(%error, "rules upstream unavailable for update; storing locally");
            }
        }
    }
    let updated = service
        .run(move |store| {
            let Some(mut record) = store.get(&message.id)? else {
                return Ok(false);
            };
            record.knowledge = message.knowledge;
            record.title = message.title;
            store.upsert(&record)?;
            store.record_update(&record.id)?;
            Ok(true)
        })
        .await?;
    Ok(super::proto_response(&KnowledgeBaseUpdateResponse {
        success: updated,
    }))
}

/// Deletes a rule and its metadata entry; removing an absent id still succeeds.
pub async fn remove(
    Extension(service): Extension<KnowledgeService>,
    Extension(upstream): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = super::buffered(request).await?;
    let message: KnowledgeBaseRemoveRequest = protocol::decode_unary(&body)?;
    let _transaction = service.lock().await;
    if replay(&upstream, &parts.headers, &service).await? {
        match proxy::forward_buffered(&upstream, Request::from_parts(parts, Body::from(body))).await
        {
            Ok(response) if response.status.is_success() => {
                if let Ok(reply) =
                    protocol::decode_unary::<KnowledgeBaseRemoveResponse>(&response.body)
                    && reply.success
                {
                    let id = message.id.clone();
                    service.run(move |store| store.remove(&id)).await?;
                }
                return Ok(response.into_response());
            }
            Ok(response) => {
                tracing::warn!(status = %response.status, "rules upstream rejected remove; storing locally");
            }
            Err(error) => {
                tracing::warn!(%error, "rules upstream unavailable for remove; storing locally");
            }
        }
    }
    service
        .run(move |store| {
            store.remove(&message.id)?;
            store.record_remove(&message.id)
        })
        .await?;
    Ok(super::proto_response(&KnowledgeBaseRemoveResponse {
        success: true,
    }))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::super::{KNOWLEDGE_PATHS as PATHS, proto_response};
    use super::*;
    use crate::protocol::proto::agent::v1::CursorRuleSource;
    use axum::{Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
    use parking_lot::Mutex;
    use std::{collections::VecDeque, sync::Arc};
    use tokio::{net::TcpListener, task::JoinHandle};
    use tower::ServiceExt;

    struct Upstream {
        url: String,
        task: JoinHandle<()>,
    }

    impl Drop for Upstream {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn upstream(router: Router) -> Upstream {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Upstream { url, task }
    }

    fn service() -> KnowledgeService {
        let root = tempfile::tempdir().unwrap();
        KnowledgeService::with_root(root.keep().join("rules")).unwrap()
    }

    async fn offline_endpoint() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        endpoint
    }

    async fn call(service: &KnowledgeService, upstream: &str, path: &str) -> Response<Body> {
        call_with(
            service,
            upstream,
            path,
            KnowledgeBaseListRequest {
                limit: None,
                git_origin: None,
            },
        )
        .await
    }

    async fn call_with(
        service: &KnowledgeService,
        upstream: &str,
        path: &str,
        message: KnowledgeBaseListRequest,
    ) -> Response<Body> {
        Router::new()
            .route(path, post(list))
            .layer(Extension(service.clone()))
            .layer(Extension(CursorProxy::at(upstream)))
            .oneshot(
                Request::post(path)
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(protocol::encode_message(&message).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn reply(response: Response<Body>) -> KnowledgeBaseListResponse {
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        protocol::decode_unary(&body).unwrap()
    }

    fn item(id: &str, knowledge: &str) -> KnowledgeBaseListItem {
        KnowledgeBaseListItem {
            id: id.into(),
            knowledge: knowledge.into(),
            title: format!("title-{id}"),
            created_at: "2026-01-01T00:00:00.000Z".into(),
            is_generated: false,
        }
    }

    #[tokio::test]
    async fn an_online_list_replaces_the_mirror_used_by_run_ready() {
        let server = upstream(Router::new().route(
            super::super::KNOWLEDGE_PATHS[1],
            post(|| async {
                super::super::proto_response(&KnowledgeBaseListResponse {
                    success: true,
                    all_results: vec![item("17353272", "使用中文输出结果")],
                })
            }),
        ))
        .await;
        let service = service();
        let response = call(&service, &server.url, super::super::KNOWLEDGE_PATHS[1]).await;
        assert!(reply(response).await.success);
        let rules = service.local_cursor_rules().await;
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].full_path, "17353272");
        assert_eq!(rules[0].content, "使用中文输出结果");
        assert_eq!(rules[0].source, i32::from(CursorRuleSource::User));
        assert_eq!(
            service
                .run(|store| Ok(store.journal_front()))
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_filtered_list_does_not_replace_the_full_mirror() {
        let server = upstream(Router::new().route(
            super::super::KNOWLEDGE_PATHS[1],
            post(|| async {
                super::super::proto_response(&KnowledgeBaseListResponse {
                    success: true,
                    all_results: vec![item("repo-rule", "repository only")],
                })
            }),
        ))
        .await;
        let service = service();
        service
            .run(|store| {
                store.upsert(&RuleRecord {
                    id: "global-rule".into(),
                    knowledge: "global rule".into(),
                    title: "global".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                    is_generated: false,
                    git_origin: String::new(),
                })
            })
            .await
            .unwrap();
        let response = call_with(
            &service,
            &server.url,
            super::super::KNOWLEDGE_PATHS[1],
            KnowledgeBaseListRequest {
                limit: None,
                git_origin: Some("https://github.com/example/repo".into()),
            },
        )
        .await;
        assert!(reply(response).await.success);
        let records = service.run(RuleStore::list).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "global-rule");
    }

    async fn offline_add(service: &KnowledgeService) -> String {
        let response = Router::new()
            .route(super::super::KNOWLEDGE_PATHS[0], post(add))
            .layer(Extension(service.clone()))
            .layer(Extension(CursorProxy::at(&offline_endpoint().await)))
            .oneshot(
                Request::post(super::super::KNOWLEDGE_PATHS[0])
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        protocol::encode_message(&KnowledgeBaseAddRequest {
                            knowledge: "离线规则".into(),
                            title: "offline".into(),
                            git_origin: String::new(),
                            composer_id: None,
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let added: KnowledgeBaseAddResponse = protocol::decode_unary(&body).unwrap();
        assert!(added.success);
        assert!(added.id.starts_with("local-"));
        added.id
    }

    async fn recovered_upstream() -> (Upstream, std::sync::Arc<parking_lot::Mutex<Vec<String>>>) {
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&seen);
        let list_seen = std::sync::Arc::clone(&seen);
        let server = upstream(
            Router::new()
                .route(
                    super::super::KNOWLEDGE_PATHS[0],
                    post(move |body: Bytes| {
                        let seen = std::sync::Arc::clone(&recorded);
                        async move {
                            let add: KnowledgeBaseAddRequest =
                                protocol::decode_unary(&body).unwrap();
                            seen.lock().push(add.knowledge);
                            super::super::proto_response(&KnowledgeBaseAddResponse {
                                success: true,
                                id: "upstream-id".into(),
                            })
                        }
                    }),
                )
                .route(
                    super::super::KNOWLEDGE_PATHS[1],
                    post(move || {
                        let seen = std::sync::Arc::clone(&list_seen);
                        async move {
                            assert_eq!(
                                *seen.lock(),
                                vec!["离线规则"],
                                "Add replay must complete before List"
                            );
                            super::super::proto_response(&KnowledgeBaseListResponse {
                                success: true,
                                all_results: vec![item("upstream-id", "离线规则")],
                            })
                        }
                    }),
                ),
        )
        .await;
        (server, seen)
    }

    #[tokio::test]
    async fn an_offline_add_replays_with_its_upstream_id_before_the_next_list() {
        let service = service();
        let local_id = offline_add(&service).await;
        let offline = service.run(RuleStore::list).await.unwrap();
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0].id, local_id);
        assert_eq!(
            service
                .run(|store| Ok(store.journal_front()))
                .await
                .unwrap(),
            Some(JournalEntry {
                op: JournalOp::Add,
                id: local_id.clone(),
            })
        );

        let (server, seen) = recovered_upstream().await;
        let response = call(&service, &server.url, super::super::KNOWLEDGE_PATHS[1]).await;
        assert!(reply(response).await.success);
        assert_eq!(*seen.lock(), vec!["离线规则"]);
        let records = service.run(RuleStore::list).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "upstream-id");
        assert_eq!(records[0].knowledge, "离线规则");
        assert!(
            service
                .run(move |store| store.get(&local_id))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            service
                .run(|store| Ok(store.journal_front()))
                .await
                .unwrap(),
            None
        );
    }

    enum Upd {
        Down,
        Reject,
        Ok,
    }

    struct Mock {
        log: Mutex<Vec<String>>,
        updates: Mutex<VecDeque<Upd>>,
    }

    fn replay_router(mock: Arc<Mock>) -> Router {
        let handle = |State(mock): State<Arc<Mock>>, uri: axum::http::Uri, body: Bytes| async move {
            let log = &mock.log;
            if uri.path() == PATHS[0] {
                let msg: KnowledgeBaseAddRequest = protocol::decode_unary(&body).unwrap();
                log.lock().push(format!("add:{}", msg.knowledge));
                return proto_response(&KnowledgeBaseAddResponse {
                    success: true,
                    id: "up-1".into(),
                });
            }
            if uri.path() == PATHS[2] {
                let msg: KnowledgeBaseUpdateRequest = protocol::decode_unary(&body).unwrap();
                log.lock().push(format!("upd:{}:{}", msg.id, msg.knowledge));
                return match mock.updates.lock().pop_front().unwrap() {
                    Upd::Down => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    Upd::Reject => proto_response(&KnowledgeBaseUpdateResponse { success: false }),
                    Upd::Ok => proto_response(&KnowledgeBaseUpdateResponse { success: true }),
                };
            }
            let msg: KnowledgeBaseRemoveRequest = protocol::decode_unary(&body).unwrap();
            log.lock().push(format!("rem:{}", msg.id));
            proto_response(&KnowledgeBaseRemoveResponse { success: true })
        };
        Router::new().fallback(handle).with_state(mock)
    }

    #[tokio::test]
    async fn offline_replay_preserves_failures_skips_completed_and_drops_rejects() {
        let service = service();
        let _ = offline_add(&service).await;
        let canceled = offline_add(&service).await;
        service
            .run(move |store| {
                for rule in mirror(vec![item("e1", "v2"), item("b1", "v0")]) {
                    store.upsert(&rule)?;
                }
                store.record_update("missing")?;
                store.record_update("e1")?;
                store.remove(&canceled)?;
                store.record_remove(&canceled)?;
                store.record_remove("d1")?;
                store.record_update("b1")?;
                store.record_remove("d2")
            })
            .await
            .unwrap();
        let mock = Arc::new(Mock {
            log: Mutex::new(Vec::new()),
            updates: Mutex::new(VecDeque::from([Upd::Down, Upd::Ok, Upd::Reject])),
        });
        let server = upstream(replay_router(Arc::clone(&mock))).await;
        let (proxy, headers) = (CursorProxy::at(&server.url), axum::http::HeaderMap::new());
        assert!(!replay(&proxy, &headers, &service).await.unwrap());
        assert_eq!(*mock.log.lock(), ["add:离线规则", "upd:e1:v2"]);
        let (next, edit, added) = service
            .run(|s| Ok((s.journal_front(), s.get("e1")?, s.get("up-1")?)))
            .await
            .unwrap();
        let next = next.unwrap();
        assert_eq!((next.op, next.id.as_str()), (JournalOp::Update, "e1"));
        assert_eq!(edit.unwrap().knowledge, "v2");
        assert!(added.is_some());
        mock.log.lock().clear();
        assert!(replay(&proxy, &headers, &service).await.unwrap());
        assert_eq!(
            *mock.log.lock(),
            ["upd:e1:v2", "rem:d1", "upd:b1:v0", "rem:d2"]
        );
        assert_eq!(service.run(|s| Ok(s.journal_front())).await.unwrap(), None);
        assert_eq!(mock.updates.lock().len(), 0);
    }
}
