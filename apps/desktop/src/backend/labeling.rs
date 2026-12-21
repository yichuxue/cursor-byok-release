//! Local no-op handlers for Cursor's managed-local turn labeling RPCs.
//!
//! Cursor's `daemon.cjs` posts the resolved model id from `RunReady` to these
//! unary RPCs after each turn. For BYOK models (`custom:<provider>/<model>`),
//! Cursor's upstream rejects the model name with `ERROR_BAD_MODEL_NAME`, so the
//! local backend absorbs them with an empty `google.protobuf.Empty` reply.

use axum::{
    body::{Body, Bytes},
    http::{Request, Response},
};

use crate::Result;

/// Paths served by this module, in route order.
pub(crate) const LABELING_PATHS: [&str; 2] = [
    "/aiserver.v1.InferenceService/RecordAgentFollowupClassification",
    "/aiserver.v1.InferenceService/RecordAgentPostTurnLabeling",
];

/// Answers `InferenceService/RecordAgentFollowupClassification` with an empty
/// `google.protobuf.Empty` protobuf reply.
pub(crate) async fn record_followup_classification(
    request: Request<Body>,
) -> Result<Response<Body>> {
    empty_ack(request).await
}

/// Answers `InferenceService/RecordAgentPostTurnLabeling` with an empty
/// `google.protobuf.Empty` protobuf reply.
pub(crate) async fn record_post_turn_labeling(request: Request<Body>) -> Result<Response<Body>> {
    empty_ack(request).await
}

async fn empty_ack(request: Request<Body>) -> Result<Response<Body>> {
    super::read_body(request.into_body()).await?;
    Ok(super::proto_bytes_response(Bytes::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::{provides, proxy::CursorProxy, router_for_test},
        loop_service::KnowledgeService,
    };
    use axum::{
        body::to_bytes,
        http::{StatusCode, header},
    };
    use futures_util::stream;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tower::ServiceExt;

    #[test]
    fn labeling_paths_are_owned_by_local_backend() {
        for path in LABELING_PATHS {
            let head = crate::harness::RequestHead {
                host: "api2.cursor.sh",
                method: &axum::http::Method::POST,
                path,
                content_type: Some("application/connect+proto"),
            };
            assert!(
                provides(&head),
                "{path} must be intercepted locally instead of forwarded to api2.cursor.sh"
            );
        }
    }

    #[tokio::test]
    async fn labeling_rpcs_drain_request_and_return_empty_proto() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let router = router_for_test(knowledge, CursorProxy::default());

        for path in LABELING_PATHS {
            let drained = Arc::new(AtomicBool::new(false));
            let observed = Arc::clone(&drained);
            let body = Body::from_stream(stream::once(async move {
                observed.store(true, Ordering::SeqCst);
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b"labeling-payload"))
            }));
            let response = router
                .clone()
                .oneshot(
                    Request::post(path)
                        .header(header::CONTENT_TYPE, "application/proto")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK, "path {path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/proto",
                "path {path}"
            );
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                "0",
                "path {path}"
            );
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert!(bytes.is_empty(), "path {path} must return empty protobuf");
            assert!(
                drained.load(Ordering::SeqCst),
                "path {path} must drain request body"
            );
        }
    }
}
