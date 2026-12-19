//! External OpenAI and Anthropic compatible API.
mod access;
mod capabilities;
mod direct;
mod models;
mod output;
mod projection;
mod protocol;

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{calls::external, provider::Provider, store::Store, Error};

use self::{access::Access, protocol::Protocol};
pub(crate) use access::LocalAccess;
pub use direct::NativeForwarder;

#[derive(Clone)]
struct ApiState {
    store: Store,
    provider: Arc<dyn Provider>,
    native: Option<NativeForwarder>,
    shutdown: CancellationToken,
    access: Access,
}

pub fn router(
    store: Store,
    provider: Arc<dyn Provider>,
    native: Option<NativeForwarder>,
    shutdown: CancellationToken,
) -> Router {
    routes(ApiState {
        store,
        provider,
        native,
        shutdown,
        access: Access::Stored,
    })
}

pub(crate) fn desktop_router(
    store: Store,
    provider: Arc<dyn Provider>,
    native: NativeForwarder,
    shutdown: CancellationToken,
    access: LocalAccess,
) -> Router {
    routes(ApiState {
        store,
        provider,
        native: Some(native),
        shutdown,
        access: Access::Local(access),
    })
}

fn routes(state: ApiState) -> Router {
    let endpoint = |protocol| post(invoke).layer(Extension(protocol));
    Router::new()
        .route("/byok/v1/models", get(list_models))
        .route("/byok/v1/chat/completions", endpoint(Protocol::Chat))
        .route("/byok/v1/responses", endpoint(Protocol::Responses))
        .route("/byok/v1/messages", endpoint(Protocol::Messages))
        .with_state(state)
}

fn api_error(status: StatusCode, message: impl std::fmt::Display) -> Response {
    (status, Json(json!({"error":{"message":message.to_string(),"type":if status.is_client_error() { "invalid_request_error" } else { "server_error" }}}))).into_response()
}

async fn list_models(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    if let Err(error) = state.authorize(&headers).await {
        return *error;
    }
    match models::list(&state.store, None).await {
        Ok((models, _)) => Json(models::response(&models, state.local())).into_response(),
        Err(_) if state.local() => api_error(StatusCode::CONFLICT, "model catalog unavailable"),
        Err(error) => api_error(StatusCode::CONFLICT, error),
    }
}

async fn invoke(
    State(state): State<ApiState>,
    Extension(protocol): Extension<Protocol>,
    request: Request,
) -> Response {
    let (headers, body, permit) = match state.accept(request).await {
        Ok(input) => input,
        Err(response) => return *response,
    };
    let response = generate(state, headers, body, protocol).await;
    match permit {
        Some(permit) => access::hold(permit, response),
        None => response,
    }
}

async fn generate(
    state: ApiState,
    headers: HeaderMap,
    mut body: Value,
    protocol: Protocol,
) -> Response {
    let local = state.local();
    if local
        && matches!(protocol, Protocol::Responses)
        && body.get("background").is_some_and(|value| value != false)
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "background responses cannot be tracked or cancelled by this listener",
        );
    }
    let Some(public_model_id) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return api_error(StatusCode::BAD_REQUEST, "model is required");
    };
    let (models, binding) = match models::list(&state.store, Some(public_model_id)).await {
        Ok(catalog) => catalog,
        Err(_) if local => return api_error(StatusCode::CONFLICT, "model catalog unavailable"),
        Err(error) => return api_error(StatusCode::CONFLICT, error),
    };
    if models.len() > 1 {
        return api_error(
            StatusCode::CONFLICT,
            "ambiguous public model name; assign distinct provider names before sending",
        );
    }
    let Some(model) = models.into_iter().next().filter(|model| model.selected) else {
        return api_error(StatusCode::NOT_FOUND, "model not found");
    };
    if local && !model.granted {
        return api_error(StatusCode::FORBIDDEN, Error::ModelRevoked);
    }
    if state.shutdown.is_cancelled() {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, Error::Cancelled);
    }
    if let (Some(native), Some(binding)) = (&state.native, &binding) {
        if protocol.provider_type() == binding.config.provider_type() {
            return match native
                .forward(protocol, &headers, body, binding, state.shutdown)
                .await
            {
                Ok(response) if local => access::local_response(response),
                Ok(response) => response,
                Err(Error::Cancelled) => {
                    api_error(StatusCode::SERVICE_UNAVAILABLE, Error::Cancelled)
                }
                Err(Error::ModelRevoked) => api_error(StatusCode::FORBIDDEN, Error::ModelRevoked),
                Err(_) if local => api_error(StatusCode::BAD_GATEWAY, "model request failed"),
                Err(error) => api_error(StatusCode::BAD_GATEWAY, error),
            };
        }
    }
    if local && matches!(protocol, Protocol::Responses) {
        if let Some(fields) = body.as_object_mut() {
            fields.remove("background");
        }
    }
    let target = binding
        .as_ref()
        .map(|binding| binding.config.provider_type());
    let parsed = match target {
        Some(crate::model::ProviderType::Gemini) => capabilities::gemini(protocol, &body).await,
        Some(provider) if protocol.provider_type() != provider => {
            projection::parse(protocol, &body)
        }
        _ => protocol::parse(protocol, &body),
    };
    drop(body);
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(error) => return api_error(StatusCode::BAD_REQUEST, error),
    };
    let mut request = parsed.request;
    request.model.model_id = model.internal_id;
    let output = output::Output::for_request(&request.model);
    let provider = binding
        .and_then(|binding| state.provider.bind_model(binding))
        .unwrap_or(state.provider);
    let (id, stream) =
        external::projected(provider.as_ref(), request, state.shutdown.child_token());
    if parsed.stream {
        output::streamed(protocol, stream, id, parsed.public_model_id, output, local)
    } else {
        match output::complete(protocol, stream, &id, &parsed.public_model_id, output).await {
            Ok(response) => response.into_response(),
            Err(Error::Cancelled) => api_error(StatusCode::SERVICE_UNAVAILABLE, Error::Cancelled),
            Err(Error::ModelRevoked) => api_error(StatusCode::FORBIDDEN, Error::ModelRevoked),
            Err(_) if local => api_error(StatusCode::BAD_GATEWAY, "model request failed"),
            Err(Error::Protocol(message)) => api_error(StatusCode::BAD_REQUEST, message),
            Err(error) => api_error(StatusCode::BAD_GATEWAY, error),
        }
    }
}
