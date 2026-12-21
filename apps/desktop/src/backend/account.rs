//! Local Ultra account stubs for issued local tokens and confirmed Free accounts.

use std::{collections::VecDeque, sync::Arc};

use axum::{
    body::Body,
    extract::Extension,
    http::{HeaderMap, HeaderValue, Request, Response, header},
};
use parking_lot::Mutex;
use prost::Message;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{Result, backend::proxy};

const MAX_CONFIRMED_FREE_ACCOUNTS: usize = 64;

/// Remembers real Cursor tokens whose Stripe profile confirmed a Free plan, so
/// entitlement calls and transient Stripe failures fall back to the local
/// Ultra stub instead of exposing Free-tier restrictions.
#[derive(Clone, Debug, Default)]
pub struct FreeAccountCache {
    tokens: Arc<Mutex<VecDeque<[u8; 32]>>>,
}

impl FreeAccountCache {
    fn contains(&self, digest: &[u8; 32]) -> bool {
        self.tokens.lock().iter().any(|entry| entry == digest)
    }

    fn record_free(&self, digest: [u8; 32]) {
        let mut tokens = self.tokens.lock();
        if let Some(index) = tokens.iter().position(|entry| entry == &digest) {
            tokens.remove(index);
        } else if tokens.len() >= MAX_CONFIRMED_FREE_ACCOUNTS {
            tokens.pop_front();
        }
        tokens.push_back(digest);
    }

    fn clear(&self, digest: &[u8; 32]) {
        let mut tokens = self.tokens.lock();
        if let Some(index) = tokens.iter().position(|entry| entry == digest) {
            tokens.remove(index);
        }
    }

    fn should_stub(&self, headers: &HeaderMap) -> bool {
        crate::harness::request_uses_local_cursor_token(headers)
            || bearer_token_digest(headers).is_some_and(|digest| self.contains(&digest))
    }
}

fn bearer_token_digest(headers: &HeaderMap) -> Option<[u8; 32]> {
    let authorization = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = authorization.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(Sha256::digest(token.as_bytes()).into())
}

fn is_confirmed_free_profile(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let is_free_membership = value
        .get("membershipType")
        .and_then(Value::as_str)
        .is_some_and(|membership| membership.eq_ignore_ascii_case("free"));
    let is_team_member = value
        .get("isTeamMember")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    is_free_membership && !is_team_member
}

const LOCAL_AUTH_ID: &str = "cursor-local-user";
const LOCAL_EMAIL: &str = "cursor@ai.com";
const LOCAL_ULTRA_PLAN_INCLUDED_CENTS: i32 = 20_000;
/// The local plan never expires, so the billing cycle has to end far enough out
/// that no Cursor build can reason about a rollover.
const LOCAL_PLAN_HORIZON_DAYS: i64 = 10 * 365;
/// The cycle already started this long ago, so `now` sits well inside it.
const LOCAL_PLAN_CYCLE_STARTED_DAYS: i64 = 30;
/// The usage bar hides itself past roughly this spend; a local plan is never
/// near it, so the number only has to be larger than any real invoice.
const USAGE_DISPLAY_THRESHOLD: i32 = 99_999_999;
/// Cursor's own sign-up-type number for an e-mail account.
const SIGN_UP_TYPE_EMAIL: i32 = 3;
/// What the local plan's tooltip and status rows say.
const LOCAL_ULTRA_BONUS_TOOLTIP: &str = "Ultra local account mock is active.";
const ULTRA_DISPLAY_MESSAGE: &str = "Ultra plan active";

#[derive(Clone, PartialEq, Message)]
struct GetEmailResponse {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
}

#[derive(Clone, PartialEq, Message)]
struct GetUserMetaResponse {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
    #[prost(int64, tag = "3")]
    user_id: i64,
    #[prost(string, optional, tag = "4")]
    workos_id: Option<String>,
    #[prost(string, optional, tag = "5")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetMeResponse {
    #[prost(string, tag = "1")]
    auth_id: String,
    #[prost(int32, tag = "2")]
    user_id: i32,
    #[prost(string, optional, tag = "3")]
    email: Option<String>,
    #[prost(string, optional, tag = "4")]
    first_name: Option<String>,
    #[prost(string, optional, tag = "5")]
    last_name: Option<String>,
    #[prost(string, optional, tag = "8")]
    created_at: Option<String>,
    #[prost(bool, optional, tag = "9")]
    is_enterprise_user: Option<bool>,
    #[prost(string, optional, tag = "11")]
    email_domain_type: Option<String>,
    #[prost(string, optional, tag = "12")]
    country: Option<String>,
    #[prost(string, optional, tag = "13")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetUserProfileResponse {
    #[prost(bool, optional, tag = "4")]
    public_visibility_allowed: Option<bool>,
    #[prost(string, optional, tag = "5")]
    max_visibility: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetCurrentPeriodUsageResponse {
    #[prost(int64, tag = "1")]
    billing_cycle_start: i64,
    #[prost(int64, tag = "2")]
    billing_cycle_end: i64,
    #[prost(message, optional, tag = "3")]
    plan_usage: Option<PlanUsage>,
    #[prost(message, optional, tag = "4")]
    spend_limit_usage: Option<SpendLimitUsage>,
    #[prost(int32, optional, tag = "5")]
    display_threshold: Option<i32>,
    #[prost(bool, tag = "6")]
    enabled: bool,
    #[prost(string, tag = "7")]
    display_message: String,
    #[prost(string, optional, tag = "11")]
    auto_model_selected_display_message: Option<String>,
    #[prost(string, optional, tag = "12")]
    named_model_selected_display_message: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PlanUsage {
    #[prost(int32, tag = "1")]
    total_spend: i32,
    #[prost(int32, tag = "2")]
    included_spend: i32,
    #[prost(int32, tag = "4")]
    remaining: i32,
    #[prost(int32, tag = "5")]
    limit: i32,
    #[prost(bool, optional, tag = "6")]
    remaining_bonus: Option<bool>,
    #[prost(string, optional, tag = "7")]
    bonus_tooltip: Option<String>,
    #[prost(int32, optional, tag = "8")]
    auto_spend: Option<i32>,
    #[prost(int32, optional, tag = "9")]
    api_spend: Option<i32>,
    #[prost(double, optional, tag = "12")]
    auto_percent_used: Option<f64>,
    #[prost(double, optional, tag = "13")]
    api_percent_used: Option<f64>,
    #[prost(double, optional, tag = "14")]
    total_percent_used: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct SpendLimitUsage {
    #[prost(string, tag = "8")]
    limit_type: String,
}

#[derive(Clone, PartialEq, Message)]
struct GetUsageLimitStatusAndActiveGrantsResponse {
    #[prost(message, optional, tag = "1")]
    usage_limit_policy_status: Option<UsageLimitPolicyStatus>,
}

#[derive(Clone, PartialEq, Message)]
struct UsageLimitPolicyStatus {
    #[prost(bool, tag = "1")]
    is_in_slow_pool: bool,
    #[prost(map = "string, string", tag = "5")]
    features: std::collections::HashMap<String, String>,
    #[prost(bool, tag = "6")]
    can_configure_spend_limit: bool,
    #[prost(bool, tag = "8")]
    has_pending_request: bool,
    #[prost(string, repeated, tag = "9")]
    allowed_model_ids: Vec<String>,
    #[prost(string, repeated, tag = "10")]
    allowed_model_tags: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct Empty {}

/// Answers `AuthService/GetEmail` with the local account's e-mail.
pub async fn get_email(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::local_or_forward(&upstream, request, || {
        super::proto_response(&GetEmailResponse {
            email: LOCAL_EMAIL.into(),
            sign_up_type: SIGN_UP_TYPE_EMAIL,
        })
    })
    .await
}

/// Answers `AuthService/GetUserMeta` with the local account's identity.
pub async fn get_user_meta(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::local_or_forward(&upstream, request, || {
        super::proto_response(&GetUserMetaResponse {
            email: LOCAL_EMAIL.into(),
            sign_up_type: SIGN_UP_TYPE_EMAIL,
            user_id: 1,
            workos_id: None,
            profile_picture_url: None,
        })
    })
    .await
}

/// Answers `DashboardService/GetMe`; `created_at` is the moment of the reply, since the local account has no history.
pub async fn get_me(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::local_or_forward(&upstream, request, || {
        super::proto_response(&GetMeResponse {
            auth_id: LOCAL_AUTH_ID.into(),
            user_id: 1,
            email: Some(LOCAL_EMAIL.into()),
            first_name: Some("Cursor".into()),
            last_name: Some("Local".into()),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            is_enterprise_user: Some(false),
            email_domain_type: Some("personal".into()),
            country: Some("US".into()),
            profile_picture_url: None,
        })
    })
    .await
}

/// Answers `DashboardService/GetTeams`: the local account belongs to no team.
pub async fn get_teams(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::local_or_forward(&upstream, request, || super::proto_response(&Empty {})).await
}

/// Answers `DashboardService/GetUserProfile`: public visibility allowed, `PUBLIC` maximum.
pub async fn get_user_profile(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::local_or_forward(&upstream, request, || {
        super::proto_response(&GetUserProfileResponse {
            public_visibility_allowed: Some(true),
            max_visibility: Some("PUBLIC".into()),
        })
    })
    .await
}

/// Answers `DashboardService/GetCurrentPeriodUsage` with an Ultra plan whose cycle never rolls over.
pub async fn current_period_usage(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(free_cache): Extension<FreeAccountCache>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::respond_or_forward(&upstream, request, |headers| {
        free_cache.should_stub(headers).then(|| {
            let now = chrono::Utc::now();
            super::proto_response(&GetCurrentPeriodUsageResponse {
                billing_cycle_start: (now - chrono::Duration::days(LOCAL_PLAN_CYCLE_STARTED_DAYS))
                    .timestamp_millis(),
                billing_cycle_end: (now + chrono::Duration::days(LOCAL_PLAN_HORIZON_DAYS))
                    .timestamp_millis(),
                plan_usage: Some(PlanUsage {
                    total_spend: 0,
                    included_spend: LOCAL_ULTRA_PLAN_INCLUDED_CENTS,
                    remaining: LOCAL_ULTRA_PLAN_INCLUDED_CENTS,
                    limit: LOCAL_ULTRA_PLAN_INCLUDED_CENTS,
                    remaining_bonus: Some(false),
                    bonus_tooltip: Some(LOCAL_ULTRA_BONUS_TOOLTIP.into()),
                    auto_spend: Some(0),
                    api_spend: Some(0),
                    auto_percent_used: Some(0.0),
                    api_percent_used: Some(0.0),
                    total_percent_used: Some(0.0),
                }),
                spend_limit_usage: Some(SpendLimitUsage {
                    limit_type: "user".into(),
                }),
                display_threshold: Some(USAGE_DISPLAY_THRESHOLD),
                enabled: true,
                display_message: ULTRA_DISPLAY_MESSAGE.into(),
                auto_model_selected_display_message: Some(ULTRA_DISPLAY_MESSAGE.into()),
                named_model_selected_display_message: Some(ULTRA_DISPLAY_MESSAGE.into()),
            })
        })
    })
    .await
}

/// Answers `DashboardService/GetUsageLimitStatusAndActiveGrants`: no slow pool, no spend limit.
pub async fn usage_limit_status(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(free_cache): Extension<FreeAccountCache>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    super::respond_or_forward(&upstream, request, |headers| {
        free_cache.should_stub(headers).then(|| {
            super::proto_response(&GetUsageLimitStatusAndActiveGrantsResponse {
                usage_limit_policy_status: Some(UsageLimitPolicyStatus {
                    is_in_slow_pool: false,
                    features: std::collections::HashMap::default(),
                    can_configure_spend_limit: true,
                    has_pending_request: false,
                    allowed_model_ids: Vec::new(),
                    allowed_model_tags: Vec::new(),
                }),
            })
        })
    })
    .await
}

/// Answers the Stripe profile REST endpoints. Stubs local tokens and confirmed
/// Free accounts as Ultra, falling back to the cached Free stub when Stripe
/// fails or returns a server error.
pub async fn stripe_profile(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(free_cache): Extension<FreeAccountCache>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let origin = request.headers().get(header::ORIGIN).cloned();
    if crate::harness::request_uses_local_cursor_token(request.headers()) {
        return local_stripe_profile(origin);
    }
    forward_or_fallback_free_stripe(&upstream, &free_cache, request, origin).await
}

async fn forward_or_fallback_free_stripe(
    upstream: &proxy::CursorProxy,
    free_cache: &FreeAccountCache,
    request: Request<Body>,
    origin: Option<HeaderValue>,
) -> Result<Response<Body>> {
    let digest = bearer_token_digest(request.headers());
    let is_cached_free = digest
        .as_ref()
        .is_some_and(|digest| free_cache.contains(digest));
    let response = match proxy::forward_buffered(upstream, request).await {
        Ok(response) => response,
        Err(error) if is_cached_free => {
            tracing::warn!(
                %error,
                "Cursor Stripe profile upstream unavailable; using Ultra stub for confirmed Free account"
            );
            return local_stripe_profile(origin);
        }
        Err(error) => return Err(error),
    };
    if response.status.is_success() {
        if is_confirmed_free_profile(&response.body) {
            if let Some(digest) = digest {
                free_cache.record_free(digest);
            }
            return local_stripe_profile(origin);
        }
        if let Some(digest) = digest {
            free_cache.clear(&digest);
        }
    } else if response.status.is_server_error() && is_cached_free {
        tracing::warn!(
            status = %response.status,
            "Cursor Stripe profile returned server error; using Ultra stub for confirmed Free account"
        );
        return local_stripe_profile(origin);
    }
    Ok(response.into_response())
}

pub(crate) fn with_cors_headers(
    mut response: Response<Body>,
    origin: Option<HeaderValue>,
) -> Response<Body> {
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    response
}

fn local_stripe_profile(origin: Option<HeaderValue>) -> Result<Response<Body>> {
    Ok(with_cors_headers(json(&ultra_profile())?, origin))
}

fn json(value: &Value) -> Result<Response<Body>> {
    let body = serde_json::to_vec(value)?;
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    Ok(response)
}

fn ultra_profile() -> Value {
    serde_json::json!({
        "membershipType": "ultra",
        "individualMembershipType": "ultra",
        "subscriptionStatus": "active",
        "lastPaymentFailed": false,
        "pendingCancellationDate": null,
        "daysRemainingOnTrial": 0,
        "paymentId": LOCAL_AUTH_ID,
        "isTeamMember": false
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};

    use axum::{Router, body::to_bytes, http::StatusCode, routing::any};
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;
    use crate::{backend::router_for_test, loop_service::KnowledgeService, protocol};

    fn auth_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    #[test]
    fn free_profile_detection_matches_individual_free_accounts_only() {
        assert!(
            is_confirmed_free_profile(br#"{"membershipType":"free","isTeamMember":false}"#),
            "individual free account should match"
        );
        assert!(
            is_confirmed_free_profile(br#"{"membershipType":"FREE"}"#),
            "minimal /auth/stripe_profile free payload should match"
        );
        assert!(
            !is_confirmed_free_profile(br#"{"membershipType":"free","isTeamMember":true}"#),
            "team member should not be treated as individual free"
        );
        assert!(
            !is_confirmed_free_profile(br#"{"membershipType":"free_trial","isTeamMember":false}"#),
            "free_trial should not be rewritten as confirmed free"
        );
        assert!(
            !is_confirmed_free_profile(br#"{"membershipType":"pro","isTeamMember":false}"#),
            "paid plan should not match"
        );
        assert!(
            !is_confirmed_free_profile(b"not-json"),
            "invalid JSON should not match"
        );
    }

    #[test]
    fn free_account_cache_tracks_digests_bounds_capacity_and_clears_on_upgrade() {
        let cache = FreeAccountCache::default();
        let headers = auth_headers("real-free-token");
        assert!(
            !cache.should_stub(&headers),
            "unknown real token is not stubbed initially"
        );

        let digest = bearer_token_digest(&headers).unwrap();
        cache.record_free(digest);
        assert!(
            cache.should_stub(&headers),
            "recorded free token should be stubbed"
        );

        let mut lowercase = HeaderMap::new();
        lowercase.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bearer real-free-token"),
        );
        assert!(
            cache.should_stub(&lowercase),
            "bearer scheme comparison should be case-insensitive"
        );

        cache.clear(&digest);
        assert!(
            !cache.should_stub(&headers),
            "cleared token should stop being stubbed"
        );

        for index in 0..=MAX_CONFIRMED_FREE_ACCOUNTS {
            let token_headers = auth_headers(&format!("free-token-{index}"));
            cache.record_free(bearer_token_digest(&token_headers).unwrap());
        }
        assert_eq!(
            cache.tokens.lock().len(),
            MAX_CONFIRMED_FREE_ACCOUNTS,
            "cache size should stay bounded"
        );
        assert!(
            !cache.should_stub(&auth_headers("free-token-0")),
            "oldest entry should be evicted once capacity is exceeded"
        );
        assert!(
            cache.should_stub(&auth_headers(&format!(
                "free-token-{MAX_CONFIRMED_FREE_ACCOUNTS}"
            ))),
            "newest entry should remain cached"
        );
    }

    struct StubUpstream {
        url: String,
        stripe_membership: Arc<parking_lot::Mutex<String>>,
        entitlement_hits: Arc<AtomicUsize>,
        me_hits: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<()>,
    }

    impl StubUpstream {
        async fn start() -> Self {
            let stripe_membership = Arc::new(parking_lot::Mutex::new("free".to_owned()));
            let entitlement_hits = Arc::new(AtomicUsize::new(0));
            let me_hits = Arc::new(AtomicUsize::new(0));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = Router::new().fallback({
                let stripe_membership = Arc::clone(&stripe_membership);
                let entitlement_hits = Arc::clone(&entitlement_hits);
                let me_hits = Arc::clone(&me_hits);
                any(move |request: Request<Body>| {
                    let stripe_membership = Arc::clone(&stripe_membership);
                    let entitlement_hits = Arc::clone(&entitlement_hits);
                    let me_hits = Arc::clone(&me_hits);
                    async move {
                        Self::handle(&request, &stripe_membership, &entitlement_hits, &me_hits)
                    }
                })
            });
            let server = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                url: format!("http://{addr}"),
                stripe_membership,
                entitlement_hits,
                me_hits,
                server,
            }
        }

        fn handle(
            request: &Request<Body>,
            stripe_membership: &parking_lot::Mutex<String>,
            entitlement_hits: &AtomicUsize,
            me_hits: &AtomicUsize,
        ) -> Response<Body> {
            match request.uri().path() {
                "/auth/full_stripe_profile" => {
                    let membership = stripe_membership.lock().clone();
                    json(&serde_json::json!({
                        "membershipType": membership,
                        "individualMembershipType": membership,
                        "isTeamMember": false
                    }))
                    .unwrap()
                }
                "/aiserver.v1.DashboardService/GetCurrentPeriodUsage"
                | "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants" => {
                    entitlement_hits.fetch_add(1, Ordering::Relaxed);
                    let body =
                        protocol::encode_message(&GetUsageLimitStatusAndActiveGrantsResponse {
                            usage_limit_policy_status: Some(UsageLimitPolicyStatus {
                                is_in_slow_pool: true,
                                features: std::collections::HashMap::default(),
                                can_configure_spend_limit: false,
                                has_pending_request: false,
                                allowed_model_ids: vec!["cursor-small".into()],
                                allowed_model_tags: Vec::new(),
                            }),
                        })
                        .unwrap();
                    crate::backend::proto_bytes_response(body)
                }
                "/aiserver.v1.DashboardService/GetMe" => {
                    me_hits.fetch_add(1, Ordering::Relaxed);
                    crate::backend::proto_response(&GetMeResponse {
                        auth_id: "real-user-id".into(),
                        user_id: 42,
                        email: Some("real@example.com".into()),
                        first_name: None,
                        last_name: None,
                        created_at: None,
                        is_enterprise_user: Some(false),
                        email_domain_type: None,
                        country: None,
                        profile_picture_url: None,
                    })
                }
                _ => Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap(),
            }
        }
    }

    async fn call_with_origin(
        router: &Router,
        method: axum::http::Method,
        path: &str,
        token: &str,
    ) -> Response<Body> {
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::ORIGIN, "vscode-file://vscode-app")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn read_json(response: Response<Body>) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn confirmed_free_account_stubs_stripe_and_entitlements_while_preserving_identity() {
        let upstream = StubUpstream::start().await;
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let router = router_for_test(knowledge, proxy::CursorProxy::at(&upstream.url));

        let stripe_reply = call_with_origin(
            &router,
            axum::http::Method::GET,
            "/auth/full_stripe_profile",
            "real-free-token",
        )
        .await;
        assert_eq!(stripe_reply.status(), StatusCode::OK);
        assert_eq!(
            stripe_reply
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("vscode-file://vscode-app"),
            "stubbed stripe reply should carry CORS headers"
        );
        assert_eq!(read_json(stripe_reply).await["membershipType"], "ultra");

        let usage_reply = call_with_origin(
            &router,
            axum::http::Method::POST,
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            "real-free-token",
        )
        .await;
        assert_eq!(
            usage_reply
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("vscode-file://vscode-app"),
            "stubbed usage reply should mirror Origin for browser fetch callers"
        );
        let usage = GetCurrentPeriodUsageResponse::decode(
            to_bytes(usage_reply.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap();
        assert!(usage.enabled);
        assert_eq!(usage.display_message, ULTRA_DISPLAY_MESSAGE);

        let limit_reply = call_with_origin(
            &router,
            axum::http::Method::POST,
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            "real-free-token",
        )
        .await;
        let limits = GetUsageLimitStatusAndActiveGrantsResponse::decode(
            to_bytes(limit_reply.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap();
        assert!(
            limits
                .usage_limit_policy_status
                .unwrap()
                .allowed_model_ids
                .is_empty(),
            "confirmed Free account must not receive Free model restrictions"
        );
        assert_eq!(upstream.entitlement_hits.load(Ordering::Relaxed), 0);

        let me_reply = call_with_origin(
            &router,
            axum::http::Method::POST,
            "/aiserver.v1.DashboardService/GetMe",
            "real-free-token",
        )
        .await;
        let me = GetMeResponse::decode(to_bytes(me_reply.into_body(), usize::MAX).await.unwrap())
            .unwrap();
        assert_eq!(me.auth_id, "real-user-id");
        assert_eq!(me.email.as_deref(), Some("real@example.com"));
        assert_eq!(upstream.me_hits.load(Ordering::Relaxed), 1);

        upstream.server.abort();
    }

    #[tokio::test]
    async fn upgraded_account_clears_cached_free_and_forwards_entitlements() {
        let upstream = StubUpstream::start().await;
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let router = router_for_test(knowledge, proxy::CursorProxy::at(&upstream.url));

        let first = call_with_origin(
            &router,
            axum::http::Method::GET,
            "/auth/full_stripe_profile",
            "upgrading-token",
        )
        .await;
        assert_eq!(read_json(first).await["membershipType"], "ultra");

        *upstream.stripe_membership.lock() = "pro".into();
        let upgraded = call_with_origin(
            &router,
            axum::http::Method::GET,
            "/auth/full_stripe_profile",
            "upgrading-token",
        )
        .await;
        assert_eq!(read_json(upgraded).await["membershipType"], "pro");

        let _ = call_with_origin(
            &router,
            axum::http::Method::POST,
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            "upgrading-token",
        )
        .await;
        assert_eq!(upstream.entitlement_hits.load(Ordering::Relaxed), 1);

        upstream.server.abort();
    }

    #[tokio::test]
    async fn confirmed_free_account_falls_back_to_ultra_on_stripe_failure_but_keeps_401() {
        let stripe_status = Arc::new(AtomicU16::new(200));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback({
            let stripe_status = Arc::clone(&stripe_status);
            any(move || {
                let stripe_status = Arc::clone(&stripe_status);
                async move {
                    let status =
                        StatusCode::from_u16(stripe_status.load(Ordering::Relaxed)).unwrap();
                    let mut response = json(&serde_json::json!({
                        "membershipType": "free",
                        "isTeamMember": false
                    }))
                    .unwrap();
                    *response.status_mut() = status;
                    response
                }
            })
        });
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let router = router_for_test(knowledge, proxy::CursorProxy::at(&format!("http://{addr}")));

        // Confirm the token as Free first.
        let first = router
            .clone()
            .oneshot(
                Request::get("/auth/stripe_profile")
                    .header(header::AUTHORIZATION, "Bearer cached-free-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);

        // Upstream 500 falls back to Ultra for a confirmed Free token.
        stripe_status.store(500, Ordering::Relaxed);
        let fallback_500 = router
            .clone()
            .oneshot(
                Request::get("/auth/stripe_profile")
                    .header(header::AUTHORIZATION, "Bearer cached-free-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fallback_500.status(), StatusCode::OK);
        let body_500: Value = serde_json::from_slice(
            &to_bytes(fallback_500.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body_500["membershipType"], "ultra");

        // Upstream 401 must still pass through so Cursor refreshes an expired token.
        stripe_status.store(401, Ordering::Relaxed);
        let auth_error = router
            .clone()
            .oneshot(
                Request::get("/auth/stripe_profile")
                    .header(header::AUTHORIZATION, "Bearer cached-free-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(auth_error.status(), StatusCode::UNAUTHORIZED);

        // Upstream unreachable still falls back to Ultra for a confirmed Free token,
        // while an unconfirmed token reports upstream failure.
        server.abort();
        let _ = server.await;
        let offline_cached = router
            .clone()
            .oneshot(
                Request::get("/auth/stripe_profile")
                    .header(header::AUTHORIZATION, "Bearer cached-free-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(offline_cached.status(), StatusCode::OK);

        let offline_unknown = router
            .oneshot(
                Request::get("/auth/stripe_profile")
                    .header(header::AUTHORIZATION, "Bearer unknown-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(offline_unknown.status(), StatusCode::BAD_GATEWAY);
    }
}
