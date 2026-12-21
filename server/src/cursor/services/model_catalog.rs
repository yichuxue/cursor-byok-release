//! Publishes the configured model catalog to Cursor.
#[cfg(test)]
mod scope_tests;

use axum::{
    body::{Body, Bytes},
    extract::{Extension, State},
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use bytes::{BufMut, BytesMut};
use prost::Message;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    cursor::protocol::{connect, proto::agent::v1 as agent},
    model::{format_token_count, parse_token_count, resolve_default_model_id, ModelConfig},
    store::{Store, DEFAULT_CONTEXT_PRESETS, DEFAULT_CONTEXT_WINDOW},
    Error, Result,
};

const REQUEST_LIMIT: usize = 64 * 1024;
const MAX_UNARY_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_CATALOG_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

async fn consume_body(request: Request<Body>) -> Result<()> {
    axum::body::to_bytes(request.into_body(), MAX_UNARY_BODY_BYTES)
        .await
        .map_err(|error| Error::Protocol(format!("cannot read request body: {error}")))?;
    Ok(())
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelsRequest {
    #[prost(bool, tag = "9")]
    for_automations: bool,
    #[prost(int32, tag = "10")]
    scope: i32,
    #[prost(string, optional, tag = "13")]
    admin_settings_group_public_id: Option<String>,
}

fn require_user_scope(body: &[u8]) -> Result<()> {
    let request = connect::decode_unary_limited::<AvailableModelsRequest>(body, REQUEST_LIMIT)?;
    if request.for_automations
        || !matches!(request.scope, 0 | 1)
        || request.admin_settings_group_public_id.is_some()
    {
        return Err(Error::Protocol(
            "Expected a user model catalog request".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelsAddition {
    #[prost(string, repeated, tag = "1")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    models: Vec<AvailableModel>,
    #[prost(message, optional, tag = "4")]
    composer_model_config: Option<FeatureModelConfig>,
}

#[derive(Clone, PartialEq, Message)]
struct FeatureModelConfig {
    #[prost(string, tag = "1")]
    default_model: String,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModel {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    default_on: bool,
    #[prost(bool, optional, tag = "5")]
    supports_agent: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    degradation_status: Option<i32>,
    #[prost(message, optional, tag = "8")]
    tooltip_data: Option<TooltipData>,
    #[prost(bool, optional, tag = "9")]
    supports_thinking: Option<bool>,
    #[prost(bool, optional, tag = "10")]
    supports_images: Option<bool>,
    #[prost(bool, optional, tag = "14")]
    supports_max_mode: Option<bool>,
    #[prost(int32, optional, tag = "15")]
    context_token_limit: Option<i32>,
    #[prost(string, optional, tag = "17")]
    client_display_name: Option<String>,
    #[prost(string, optional, tag = "18")]
    server_model_name: Option<String>,
    #[prost(bool, optional, tag = "19")]
    supports_non_max_mode: Option<bool>,
    #[prost(message, optional, tag = "20")]
    tooltip_data_for_max_mode: Option<TooltipData>,
    #[prost(bool, optional, tag = "21")]
    is_recommended_for_background_composer: Option<bool>,
    #[prost(bool, optional, tag = "22")]
    supports_plan_mode: Option<bool>,
    #[prost(bool, optional, tag = "23")]
    is_user_added: Option<bool>,
    #[prost(string, optional, tag = "24")]
    inputbox_short_model_name: Option<String>,
    #[prost(bool, optional, tag = "25")]
    supports_sandboxing: Option<bool>,
    #[prost(bool, optional, tag = "26")]
    supports_cmd_k: Option<bool>,
    #[prost(message, repeated, tag = "29")]
    parameter_definitions: Vec<ModelParameterDefinition>,
    #[prost(message, repeated, tag = "30")]
    variants: Vec<ModelVariant>,
    #[prost(string, repeated, tag = "36")]
    legacy_slugs: Vec<String>,
    #[prost(int32, optional, tag = "38")]
    named_model_section_index: Option<i32>,
    #[prost(string, optional, tag = "41")]
    vendor_name: Option<String>,
    #[prost(message, optional, tag = "42")]
    vendor: Option<AvailableModelVendor>,
    #[prost(message, repeated, tag = "48")]
    model_picker_badges: Vec<ModelPickerBadge>,
}

#[derive(Clone, PartialEq, Message)]
struct TooltipData {
    #[prost(string, optional, tag = "7")]
    markdown_content: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterDefinition {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, optional, tag = "3")]
    markdown_tooltip: Option<String>,
    #[prost(message, optional, tag = "4")]
    parameter_type: Option<ModelParameterType>,
    #[prost(bool, optional, tag = "5")]
    is_cycleable_by_hotkey: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterType {
    #[prost(message, optional, tag = "1")]
    boolean_parameter: Option<BooleanParameter>,
    #[prost(message, optional, tag = "2")]
    enum_parameter: Option<EnumParameter>,
}

#[derive(Clone, PartialEq, Message)]
struct BooleanParameter {
    #[prost(message, repeated, tag = "1")]
    values: Vec<BooleanParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
struct BooleanParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    display_name: Option<String>,
    #[prost(bool, optional, tag = "3")]
    increases_model_cost: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct EnumParameter {
    #[prost(message, repeated, tag = "1")]
    values: Vec<EnumParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
struct EnumParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    display_name: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelVariant {
    #[prost(message, repeated, tag = "1")]
    parameter_values: Vec<ModelParameterValue>,
    #[prost(string, tag = "2")]
    display_name: String,
    #[prost(bool, tag = "3")]
    is_max_mode: bool,
    #[prost(bool, optional, tag = "4")]
    is_default_max_config: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    is_default_non_max_config: Option<bool>,
    #[prost(message, optional, tag = "6")]
    tooltip_data: Option<TooltipData>,
    #[prost(string, optional, tag = "8")]
    display_name_outside_picker: Option<String>,
    #[prost(string, optional, tag = "9")]
    variant_string_representation: Option<String>,
    #[prost(string, optional, tag = "11")]
    legacy_slug: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterValue {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    value: String,
}

#[derive(Clone, PartialEq, Message)]
struct ModelPickerBadge {
    #[prost(string, tag = "1")]
    label: String,
    #[prost(int32, tag = "2")]
    variant: i32,
    #[prost(bool, tag = "3")]
    dismiss_on_selection: bool,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelVendor {
    #[prost(int32, tag = "1")]
    id: i32,
    #[prost(string, tag = "2")]
    display_name: String,
}

#[derive(Clone, PartialEq, Message)]
struct UsableModelsAddition {
    #[prost(message, repeated, tag = "1")]
    models: Vec<agent::ModelDetails>,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelResponse {
    #[prost(string, tag = "1")]
    model: String,
    #[prost(string, tag = "2")]
    thinking_model: String,
    #[prost(bool, tag = "3")]
    max_mode: bool,
    #[prost(string, tag = "4")]
    next_default_set_date: String,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelNudgeDataResponse {
    #[prost(string, tag = "1")]
    nudge_date: String,
    #[prost(bool, tag = "2")]
    should_default_switch_on_new_chat: bool,
    #[prost(string, repeated, tag = "3")]
    models_with_no_default_switch: Vec<String>,
    #[prost(string, tag = "4")]
    conversion_model_override: String,
}

const CLI_LOCAL_MODEL_API_KEY: &str = "cursor-byok-local";

const EFFORTS: [(&str, &str); 7] = [
    ("default", "Default"),
    ("none", "Off"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];

fn context_options(context_window_tokens: Option<u64>) -> Vec<(String, String)> {
    let mut contexts = DEFAULT_CONTEXT_PRESETS
        .into_iter()
        .map(|(value, display_name)| (value.to_owned(), display_name.to_owned()))
        .collect::<Vec<_>>();
    if let Some(tokens) = context_window_tokens {
        let value = tokens.to_string();
        let duplicate = contexts
            .iter()
            .any(|(existing, _)| parse_token_count(existing) == Some(tokens));
        if !duplicate {
            contexts.push((value, format!("{} (Custom)", format_token_count(tokens))));
        }
    }
    contexts
}

fn default_context_for_model(context_window_tokens: Option<u64>, global_default: &str) -> String {
    if let Some(tokens) = context_window_tokens {
        if let Some((preset, _)) = DEFAULT_CONTEXT_PRESETS
            .into_iter()
            .find(|(value, _)| parse_token_count(value) == Some(tokens))
        {
            return preset.to_owned();
        }
        return tokens.to_string();
    }
    if DEFAULT_CONTEXT_PRESETS
        .into_iter()
        .any(|(value, _)| value == global_default)
    {
        global_default.to_owned()
    } else {
        DEFAULT_CONTEXT_WINDOW.to_owned()
    }
}

pub async fn available_models(
    State(store): State<Store>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(catalog): Extension<super::official_catalog::OfficialCatalog>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = crate::local_app::request_uses_local_cursor_token(request.headers());
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, REQUEST_LIMIT)
        .await
        .map_err(|_| Error::Protocol("Cannot read AvailableModels request".into()))?;
    let scope = require_user_scope(&body);
    let request = Request::from_parts(parts, Body::from(body));
    if let Err(error) = scope {
        if local_auth {
            return Err(error);
        }
        return proxy::forward(Extension(proxy), request).await;
    }
    let models = store.models().await?;
    let default_context = store.default_context_window().await?;
    tracing::info!(
        model_count = models.len(),
        default_context = %default_context,
        "appending BYOK models to Cursor AvailableModels"
    );
    let composer_model_config = if local_auth {
        let stored_default = store.default_model_id().await?;
        default_model_id(&models, stored_default.as_deref())
            .map(|default_model| FeatureModelConfig { default_model })
    } else {
        None
    };
    let local = AvailableModelsAddition {
        model_names: models
            .iter()
            .map(|model| model.model_hash.clone())
            .collect(),
        models: models
            .iter()
            .map(|model| available_model(model, &default_context))
            .collect(),
        composer_model_config,
    }
    .encode_to_vec();
    if local_auth {
        return Ok(local_response(local));
    }
    let token = super::official_catalog::OfficialCatalog::token_key(request.headers());
    let has_real_cursor_auth = request.headers().contains_key(header::AUTHORIZATION)
        || request.headers().contains_key(header::COOKIE);
    let byok_hashes = models
        .iter()
        .map(|model| model.model_hash.clone())
        .collect::<std::collections::HashSet<_>>();
    match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) => merge_available_models(
            upstream,
            local,
            &catalog,
            token,
            &byok_hashes,
            has_real_cursor_auth,
        ),
        Err(error) => {
            tracing::warn!(%error, "Cursor AvailableModels upstream unavailable");
            fallback_available_models(&catalog, token, &byok_hashes, local, has_real_cursor_auth)
        }
    }
}

pub async fn usable_models(
    State(store): State<Store>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(catalog): Extension<super::official_catalog::OfficialCatalog>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let models = store.models().await?;
    let agent_models = models
        .iter()
        .filter(|model| model.provider_type().supports_agent())
        .collect::<Vec<_>>();
    tracing::info!(
        model_count = agent_models.len(),
        "appending BYOK models to Cursor GetUsableModels"
    );
    let local = UsableModelsAddition {
        models: agent_models.into_iter().map(usable_model).collect(),
    }
    .encode_to_vec();
    if crate::local_app::request_uses_local_cursor_token(request.headers()) {
        consume_body(request).await?;
        return Ok(local_response(local));
    }
    let token = super::official_catalog::OfficialCatalog::token_key(request.headers());
    let has_real_cursor_auth = request.headers().contains_key(header::AUTHORIZATION)
        || request.headers().contains_key(header::COOKIE);
    match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) => merge_usable_models(upstream, local, &catalog, token, has_real_cursor_auth),
        Err(error) => {
            tracing::warn!(%error, "Cursor GetUsableModels upstream unavailable");
            Ok(fallback_usable_models(&catalog, token, local))
        }
    }
}

pub async fn default_model_for_cli(
    State(store): State<Store>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = crate::local_app::request_uses_local_cursor_token(request.headers());
    let models = store.models().await?;
    let stored = store.default_model_id().await?;
    let local_default = default_model_details(&models, stored.as_deref());
    if !local_auth && local_default.is_none() {
        return proxy::forward(Extension(proxy), request).await;
    }
    consume_body(request).await?;
    Ok(local_response(
        agent::GetDefaultModelForCliResponse {
            model: local_default,
        }
        .encode_to_vec(),
    ))
}

pub async fn default_model(
    State(store): State<Store>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = crate::local_app::request_uses_local_cursor_token(request.headers());
    let models = store.models().await?;
    let stored = store.default_model_id().await?;
    let local_default = default_model_id(&models, stored.as_deref());
    if !local_auth && local_default.is_none() {
        return proxy::forward(Extension(proxy), request).await;
    }
    consume_body(request).await?;
    Ok(local_response(
        default_model_response(&models, stored.as_deref()).encode_to_vec(),
    ))
}

pub async fn default_model_nudge(
    State(store): State<Store>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = crate::local_app::request_uses_local_cursor_token(request.headers());
    let models = store.models().await?;
    let stored = store.default_model_id().await?;
    if !local_auth && default_model_id(&models, stored.as_deref()).is_none() {
        return proxy::forward(Extension(proxy), request).await;
    }
    consume_body(request).await?;
    Ok(local_response(
        default_model_nudge_response(&models).encode_to_vec(),
    ))
}

fn default_model_details(
    models: &[ModelConfig],
    stored_default: Option<&str>,
) -> Option<agent::ModelDetails> {
    let model_id = default_model_id(models, stored_default)?;
    models
        .iter()
        .filter(|model| model.provider_type().supports_agent())
        .find(|model| model.model_hash == model_id)
        .map(usable_model)
}

fn default_model_id(models: &[ModelConfig], stored_default: Option<&str>) -> Option<String> {
    let available = models
        .iter()
        .filter(|model| model.provider_type().supports_agent())
        .map(|model| model.model_hash.clone())
        .collect::<Vec<_>>();
    resolve_default_model_id(stored_default, &available)
}

fn default_model_response(
    models: &[ModelConfig],
    stored_default: Option<&str>,
) -> DefaultModelResponse {
    let model = default_model_id(models, stored_default).unwrap_or_default();
    DefaultModelResponse {
        thinking_model: model.clone(),
        model,
        max_mode: false,
        next_default_set_date: String::new(),
    }
}

fn default_model_nudge_response(models: &[ModelConfig]) -> DefaultModelNudgeDataResponse {
    DefaultModelNudgeDataResponse {
        nudge_date: "0".into(),
        should_default_switch_on_new_chat: false,
        models_with_no_default_switch: models
            .iter()
            .filter(|model| model.provider_type().supports_agent())
            .map(|model| model.model_hash.clone())
            .collect(),
        conversion_model_override: String::new(),
    }
}

fn is_auth_rejection(status: StatusCode) -> bool {
    matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

fn is_transient_catalog_status(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
}

fn merge_available_models(
    upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
    catalog: &super::official_catalog::OfficialCatalog,
    token: super::official_catalog::TokenKey,
    byok_hashes: &std::collections::HashSet<String>,
    has_real_cursor_auth: bool,
) -> Result<Response<Body>> {
    if !upstream.status.is_success() {
        if is_auth_rejection(upstream.status) {
            catalog.forget_token(token);
            tracing::warn!(
                status = %upstream.status,
                "Cursor AvailableModels upstream rejected credentials; evicted cached official catalog"
            );
            return if has_real_cursor_auth {
                Ok(upstream.into_response())
            } else {
                Ok(local_response(extra))
            };
        }
        if !is_transient_catalog_status(upstream.status) {
            tracing::warn!(
                status = %upstream.status,
                "Cursor AvailableModels upstream returned non-transient error; passing through"
            );
            return Ok(upstream.into_response());
        }
        tracing::warn!(
            status = %upstream.status,
            "Cursor AvailableModels upstream transiently rejected request"
        );
        return fallback_available_models(catalog, token, byok_hashes, extra, has_real_cursor_auth);
    }
    let (framed, payload) = match unary_payload(&upstream.body) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                %error,
                "Cursor model catalog frame unsupported for BYOK merge; failing open with upstream response"
            );
            return Ok(upstream.into_response());
        }
    };
    if !super::official_catalog::has_official_models(&payload) {
        tracing::warn!("Cursor AvailableModels returned no official models");
        return fallback_available_models(catalog, token, byok_hashes, extra, has_real_cursor_auth);
    }
    catalog.remember_available_models_payload(token, &payload);
    if let Ok(slugs) =
        super::official_catalog::slugs_from_available_models_payload(&payload, byok_hashes)
    {
        if !slugs.is_empty() {
            catalog.remember_available_models(token, slugs);
        }
    }
    let body = append_catalog_bytes(framed, &payload, &extra);
    Ok(upstream.with_body(body))
}

fn fallback_available_models(
    catalog: &super::official_catalog::OfficialCatalog,
    token: super::official_catalog::TokenKey,
    byok_hashes: &std::collections::HashSet<String>,
    local: Vec<u8>,
    has_real_cursor_auth: bool,
) -> Result<Response<Body>> {
    if let Some(official) = catalog.cached_available_models_payload(token) {
        catalog.seed_from_persisted_catalog(token, byok_hashes);
        tracing::warn!(
            official_bytes = official.len(),
            local_bytes = local.len(),
            "serving cached official Cursor catalog merged with live BYOK models"
        );
        let merged = append_catalog_bytes(false, &official, &local);
        return Ok(local_response(merged.to_vec()));
    }
    if has_real_cursor_auth {
        return Err(missing_catalog_error());
    }
    tracing::warn!("serving local-only Cursor catalog for unauthenticated or local-token request");
    Ok(local_response(local))
}

/// Refuses to answer a real Cursor account with a partial local-only catalog.
/// Cursor prunes every hidden model missing from a successful 200 response, so
/// a local-only fallback would silently reset `aiSettings.modelOverrideDisabled`.
fn missing_catalog_error() -> Error {
    tracing::error!(
        "no complete official Cursor catalog is cached; refusing to serve a partial catalog that would reset model preferences"
    );
    Error::Protocol(
        "Cursor AvailableModels is unavailable and no official catalog is cached".into(),
    )
}

fn merge_usable_models(
    upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
    catalog: &super::official_catalog::OfficialCatalog,
    token: super::official_catalog::TokenKey,
    has_real_cursor_auth: bool,
) -> Result<Response<Body>> {
    if !upstream.status.is_success() {
        if is_auth_rejection(upstream.status) {
            catalog.forget_token(token);
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetUsableModels upstream rejected credentials; evicted cached official catalog"
            );
            return if has_real_cursor_auth {
                Ok(upstream.into_response())
            } else {
                Ok(local_response(extra))
            };
        }
        if !is_transient_catalog_status(upstream.status) {
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetUsableModels upstream returned non-transient error; passing through"
            );
            return Ok(upstream.into_response());
        }
        tracing::warn!(
            status = %upstream.status,
            "Cursor GetUsableModels upstream transiently rejected request"
        );
        return Ok(fallback_usable_models(catalog, token, extra));
    }
    let (framed, payload) = match unary_payload(&upstream.body) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                %error,
                "Cursor model catalog frame unsupported for BYOK merge; failing open with upstream response"
            );
            return Ok(upstream.into_response());
        }
    };
    if super::official_catalog::has_usable_models(&payload) {
        catalog.remember_usable_models_payload(token, &payload);
    }
    let body = append_catalog_bytes(framed, &payload, &extra);
    Ok(upstream.with_body(body))
}

fn fallback_usable_models(
    catalog: &super::official_catalog::OfficialCatalog,
    token: super::official_catalog::TokenKey,
    local: Vec<u8>,
) -> Response<Body> {
    if let Some(official) = catalog.cached_usable_models_payload(token) {
        tracing::warn!(
            official_bytes = official.len(),
            local_bytes = local.len(),
            "serving cached official Cursor usable models merged with live BYOK models"
        );
        let merged = append_catalog_bytes(false, &official, &local);
        return local_response(merged.to_vec());
    }
    tracing::warn!("Cursor GetUsableModels using local catalog");
    local_response(local)
}

fn append_catalog_bytes(framed: bool, payload: &[u8], extra: &[u8]) -> Bytes {
    if framed {
        let mut merged = BytesMut::with_capacity(5 + payload.len() + extra.len());
        merged.put_u8(0);
        merged.put_u32((payload.len() + extra.len()) as u32);
        merged.extend_from_slice(payload);
        merged.extend_from_slice(extra);
        merged.freeze()
    } else {
        let mut merged = BytesMut::with_capacity(payload.len() + extra.len());
        merged.extend_from_slice(payload);
        merged.extend_from_slice(extra);
        merged.freeze()
    }
}

fn local_response(body: Vec<u8>) -> Response<Body> {
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length
            .to_string()
            .parse()
            .expect("body length is always a valid header value"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn unary_payload(body: &Bytes) -> Result<(bool, std::borrow::Cow<'_, [u8]>)> {
    use crate::cursor::protocol::connect::{decompress_payload_limited, COMPRESSION_FLAG};
    if body.len() < 5 {
        return Ok((false, std::borrow::Cow::Borrowed(body)));
    }
    let flags = body[0];
    let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
    if length != body.len() - 5 {
        return Ok((false, std::borrow::Cow::Borrowed(body)));
    }
    match flags {
        0 => Ok((true, std::borrow::Cow::Borrowed(&body[5..]))),
        COMPRESSION_FLAG => {
            let decompressed =
                decompress_payload_limited(flags, body.slice(5..), MAX_CATALOG_DECOMPRESSED_BYTES)?;
            Ok((true, std::borrow::Cow::Owned(decompressed.to_vec())))
        }
        _ => Err(Error::Protocol(format!(
            "cannot merge compressed or terminal model catalog frame: flags={flags}"
        ))),
    }
}

fn available_model(model: &ModelConfig, global_default_context: &str) -> AvailableModel {
    let custom_context = model
        .context_window_tokens
        .filter(|tokens| (1..=i32::MAX as u64).contains(tokens));
    let default_context = default_context_for_model(custom_context, global_default_context);
    if !model.provider_type().supports_agent() {
        let context_token_limit = custom_context
            .or_else(|| parse_token_count(&default_context))
            .and_then(|tokens| i32::try_from(tokens).ok());
        return AvailableModel {
            name: model.model_hash.clone(),
            default_on: true,
            supports_agent: Some(false),
            supports_thinking: Some(false),
            supports_images: Some(false),
            supports_max_mode: Some(false),
            supports_non_max_mode: Some(true),
            context_token_limit,
            client_display_name: Some(model.display_name.clone()),
            server_model_name: Some(model.model_hash.clone()),
            inputbox_short_model_name: Some(model.display_name.clone()),
            is_user_added: Some(true),
            ..Default::default()
        };
    }
    let contexts = context_options(custom_context);
    let tooltip = model_tooltip(model);
    let variants = model_variants(
        &model.model_hash,
        &model.display_name,
        &tooltip,
        &contexts,
        &default_context,
    );
    let legacy_slugs = variants
        .iter()
        .filter_map(|variant| variant.legacy_slug.clone())
        .collect();
    AvailableModel {
        name: model.model_hash.clone(),
        default_on: true,
        supports_agent: Some(true),
        degradation_status: Some(0),
        tooltip_data: Some(tooltip.clone()),
        supports_thinking: Some(true),
        supports_images: Some(true),
        supports_max_mode: Some(true),
        context_token_limit: None,
        is_user_added: None,
        client_display_name: Some(model.display_name.clone()),
        server_model_name: Some(model.model_hash.clone()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(tooltip),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        inputbox_short_model_name: Some(model.display_name.clone()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        parameter_definitions: model_parameters(&contexts),
        variants,
        legacy_slugs,
        named_model_section_index: Some(1),
        vendor_name: Some("cursor".into()),
        vendor: Some(AvailableModelVendor {
            id: 6,
            display_name: "Cursor".into(),
        }),
        model_picker_badges: vec![ModelPickerBadge {
            label: model
                .group_name
                .clone()
                .unwrap_or_else(|| provider_host(&model.base_url)),
            variant: 1,
            dismiss_on_selection: false,
        }],
    }
}

/// 徽章回退标签:base_url 的主机名。入库时已校验为带主机的 HTTP(S) URL,
/// 解析失败仅是理论分支,此时原样返回 base_url。
fn provider_host(base_url: &str) -> String {
    reqwest::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_else(|| base_url.trim().into())
}

fn model_parameters(contexts: &[(String, String)]) -> Vec<ModelParameterDefinition> {
    let mut parameters = vec![ModelParameterDefinition {
        id: "context".into(),
        name: "Context".into(),
        markdown_tooltip: Some("Context size used to trigger conversation compaction.".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(EnumParameter {
                values: contexts
                    .iter()
                    .map(|(value, display_name)| EnumParameterValue {
                        value: value.clone(),
                        display_name: Some(display_name.clone()),
                    })
                    .collect(),
            }),
        }),
        is_cycleable_by_hotkey: Some(false),
    }];
    parameters.push(ModelParameterDefinition {
        id: "reasoning".into(),
        name: "Effort".into(),
        markdown_tooltip: Some("Effort the model uses to generate its response.".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(EnumParameter {
                values: EFFORTS
                    .into_iter()
                    .map(|(value, display_name)| EnumParameterValue {
                        value: value.into(),
                        display_name: Some(display_name.into()),
                    })
                    .collect(),
            }),
        }),
        is_cycleable_by_hotkey: Some(true),
    });
    parameters.push(ModelParameterDefinition {
        id: "fast".into(),
        name: "Fast".into(),
        markdown_tooltip: Some("Significantly faster but consumes more usage".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: Some(BooleanParameter {
                values: vec![
                    BooleanParameterValue {
                        value: "false".into(),
                        display_name: None,
                        increases_model_cost: None,
                    },
                    BooleanParameterValue {
                        value: "true".into(),
                        display_name: Some("Fast".into()),
                        increases_model_cost: Some(true),
                    },
                ],
            }),
            enum_parameter: None,
        }),
        is_cycleable_by_hotkey: Some(false),
    });
    parameters
}

fn model_variants(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    contexts: &[(String, String)],
    default_context: &str,
) -> Vec<ModelVariant> {
    let mut variants = Vec::with_capacity(contexts.len() * EFFORTS.len() * 2);
    for (context, context_name) in contexts {
        for effort in EFFORTS {
            for fast in [false, true] {
                variants.push(model_variant(
                    name,
                    display_name,
                    tooltip,
                    context,
                    context_name,
                    default_context,
                    effort,
                    fast,
                ));
            }
        }
    }
    variants
}

#[allow(clippy::too_many_arguments)]
fn model_variant(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    context: &str,
    context_name: &str,
    default_context: &str,
    (effort, effort_name): (&str, &str),
    fast: bool,
) -> ModelVariant {
    let mut suffix = Vec::with_capacity(3);
    if context != default_context {
        suffix.push(context_name);
    }
    if effort != "default" {
        suffix.push(effort_name);
    }
    if fast {
        suffix.push("Fast");
    }
    let suffix = suffix.join(" ");
    let display_name = if suffix.is_empty() {
        display_name.to_owned()
    } else {
        format!(
            "{display_name} <span style=\"color: var(--cursor-text-tertiary);\">{suffix}</span>"
        )
    };
    let is_default = context == default_context && !fast && effort == "default";
    let parameter_values = vec![
        ModelParameterValue {
            id: "context".into(),
            value: context.into(),
        },
        ModelParameterValue {
            id: "reasoning".into(),
            value: effort.into(),
        },
        ModelParameterValue {
            id: "fast".into(),
            value: fast.to_string(),
        },
    ];
    ModelVariant {
        parameter_values,
        display_name: display_name.clone(),
        is_max_mode: false,
        is_default_max_config: is_default.then_some(true),
        is_default_non_max_config: is_default.then_some(true),
        tooltip_data: Some(tooltip.clone()),
        display_name_outside_picker: Some(display_name),
        variant_string_representation: Some(format!(
            "{name}[context={context},reasoning={effort},fast={fast}]"
        )),
        legacy_slug: Some(format!(
            "{name}-{context}-{effort}{}",
            if fast { "-fast" } else { "" }
        )),
    }
}

fn model_tooltip(model: &ModelConfig) -> TooltipData {
    TooltipData {
        markdown_content: Some(model.tooltip_data.clone()),
    }
}

fn cli_local_model_credentials() -> agent::model_details::Credentials {
    agent::model_details::Credentials::ApiKeyCredentials(agent::ApiKeyCredentials {
        api_key: CLI_LOCAL_MODEL_API_KEY.into(),
        base_url: None,
    })
}

fn usable_model(model: &ModelConfig) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: model.model_hash.clone(),
        display_model_id: model.model_hash.clone(),
        display_name: model.display_name.clone(),
        display_name_short: model.display_name.clone(),
        thinking_details: model
            .configured_effort()
            .map(|_| agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelType, OPENAI_CHAT_ENDPOINT};

    fn model() -> ModelConfig {
        ModelConfig {
            model_hash: "local-model-hash".into(),
            sort_order: 0,
            display_name: "Local Model".into(),
            group_name: None,
            model_type: ModelType::OpenAi,
            base_url: "https://provider.example/v1/chat/completions".into(),
            use_full_url: true,
            credential_ref: "provider-secret".into(),
            channel_id: None,
            tooltip_data: "Local Model".into(),
            model_id: "upstream-model".into(),
            reasoning_effort: None,
            openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: false,
            custom_headers: serde_json::json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn cli_model_details_use_local_routing_credentials() {
        let details = usable_model(&model());
        assert_eq!(details.model_id, "local-model-hash");
        assert_eq!(details.display_name, "Local Model");
        let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
            details.credentials.expect("API credentials")
        else {
            panic!("expected API key credentials");
        };
        assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
        assert_eq!(credentials.base_url, None);
        assert_ne!(credentials.api_key, "provider-secret");
    }

    #[test]
    fn gemini_catalog_declares_only_implemented_text_capabilities() {
        let mut config = model();
        config.model_type = ModelType::Gemini;
        config.context_window_tokens = Some(32768);
        let catalog = available_model(&config, DEFAULT_CONTEXT_WINDOW);
        assert_eq!(catalog.supports_agent, Some(false));
        assert_eq!(catalog.supports_images, Some(false));
        assert_eq!(catalog.supports_thinking, Some(false));
        assert_eq!(catalog.supports_max_mode, Some(false));
        assert_eq!(catalog.context_token_limit, Some(32768));
        assert!(catalog.parameter_definitions.is_empty());
        assert!(catalog.variants.is_empty());
        assert!(catalog.legacy_slugs.is_empty());

        // Without an explicit per-model limit (or with an out-of-range value), Gemini falls back to
        // the global default context window preset.
        for fallback_value in [None, Some(0), Some(i32::MAX as u64 + 1)] {
            config.context_window_tokens = fallback_value;
            let fallback = available_model(&config, "500k");
            assert_eq!(fallback.context_token_limit, Some(500_000));
            let invalid_global = available_model(&config, "invalid");
            assert_eq!(invalid_global.context_token_limit, Some(200_000));
        }
    }

    #[test]
    fn catalog_defaults_do_not_select_an_effort_or_turn_on_thinking() {
        let mut config = model();
        for saved in [None, Some("low"), Some("xhigh")] {
            config.reasoning_effort = saved.map(str::to_owned);
            let catalog = available_model(&config, DEFAULT_CONTEXT_WINDOW);
            let defaults = catalog
                .variants
                .iter()
                .filter(|variant| variant.is_default_non_max_config == Some(true))
                .collect::<Vec<_>>();
            assert_eq!(defaults.len(), 1);
            let variant = defaults[0];
            assert_eq!(variant.is_default_max_config, Some(true));
            assert!(variant
                .parameter_values
                .iter()
                .any(|parameter| { parameter.id == "reasoning" && parameter.value == "default" }));
            assert!(catalog.variants.iter().any(|variant| {
                variant
                    .parameter_values
                    .iter()
                    .any(|parameter| parameter.id == "reasoning" && parameter.value == "none")
            }));
            assert_eq!(
                usable_model(&config).thinking_details.is_some(),
                saved.is_some()
            );
        }
    }

    #[test]
    fn catalog_respects_global_default_context_and_per_model_override() {
        let mut config = model();
        let global_500k = available_model(&config, "500k");
        let default_variant = global_500k
            .variants
            .iter()
            .find(|variant| variant.is_default_non_max_config == Some(true))
            .unwrap();
        assert!(default_variant
            .parameter_values
            .iter()
            .any(|param| param.id == "context" && param.value == "500k"));

        config.context_window_tokens = Some(128_000);
        let custom_model = available_model(&config, "500k");
        let custom_default = custom_model
            .variants
            .iter()
            .find(|variant| variant.is_default_non_max_config == Some(true))
            .unwrap();
        assert!(custom_default
            .parameter_values
            .iter()
            .any(|param| param.id == "context" && param.value == "128000"));

        config.context_window_tokens = Some(1_000_000);
        let one_m = available_model(&config, "200k");
        let one_m_default = one_m
            .variants
            .iter()
            .find(|variant| variant.is_default_non_max_config == Some(true))
            .unwrap();
        assert!(one_m_default
            .parameter_values
            .iter()
            .any(|param| param.id == "context" && param.value == "1m"));

        // Out-of-range model context windows (0 or > i32::MAX) are filtered out and fall back to global default.
        for invalid in [0_u64, i32::MAX as u64 + 1] {
            config.context_window_tokens = Some(invalid);
            let filtered = available_model(&config, "800k");
            let context_param = filtered
                .parameter_definitions
                .iter()
                .find(|param| param.id == "context")
                .unwrap();
            let values = &context_param
                .parameter_type
                .as_ref()
                .unwrap()
                .enum_parameter
                .as_ref()
                .unwrap()
                .values;
            assert_eq!(values.len(), DEFAULT_CONTEXT_PRESETS.len());
            assert!(values.iter().all(|v| v.value != invalid.to_string()));
            let default = filtered
                .variants
                .iter()
                .find(|variant| variant.is_default_non_max_config == Some(true))
                .unwrap();
            assert!(default
                .parameter_values
                .iter()
                .any(|param| param.id == "context" && param.value == "800k"));
        }
    }

    #[test]
    fn cli_and_editor_require_an_explicit_available_default() {
        let mut second = model();
        second.model_hash = "second-model-hash".into();
        second.display_name = "Second Model".into();
        let models = vec![model(), second];

        assert!(default_model_details(&models, None).is_none());
        assert!(default_model_response(&models, None).model.is_empty());

        let details =
            default_model_details(&models, Some("second-model-hash")).expect("default model");
        assert_eq!(details.model_id, "second-model-hash");
        assert_eq!(details.display_name, "Second Model");

        let response = default_model_response(&models, Some("second-model-hash"));
        assert_eq!(response.model, "second-model-hash");
        assert_eq!(response.thinking_model, "second-model-hash");

        let stale = default_model_response(&models, Some("deleted-model"));
        assert!(stale.model.is_empty());
        assert!(stale.thinking_model.is_empty());
        assert!(default_model_details(&models, Some("deleted-model")).is_none());

        let nudge = default_model_nudge_response(&models);
        assert_eq!(
            nudge.models_with_no_default_switch,
            vec!["local-model-hash", "second-model-hash"]
        );
    }

    use crate::api::cursor::proxy;
    use crate::cursor::protocol::connect::COMPRESSION_FLAG;
    use axum::body::Bytes;
    use bytes::BufMut;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;

    #[derive(Clone, PartialEq, Message)]
    struct UpstreamModelsStub {
        #[prost(string, tag = "1")]
        model_id: String,
    }

    fn gzip_connect_body(payload: &[u8]) -> Bytes {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(payload).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut frame = BytesMut::with_capacity(5 + compressed.len());
        frame.put_u8(COMPRESSION_FLAG);
        frame.put_u32(compressed.len() as u32);
        frame.extend_from_slice(&compressed);
        frame.freeze()
    }

    #[tokio::test]
    async fn merge_usable_models_decompresses_gzip_upstream_and_appends_byok() {
        let catalog = super::super::official_catalog::OfficialCatalog::new();
        let upstream_payload = UpstreamModelsStub {
            model_id: "official-model".into(),
        }
        .encode_to_vec();
        let upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers: Default::default(),
            body: gzip_connect_body(&upstream_payload),
        };
        let local = b"byok-tail".to_vec();
        let response = merge_usable_models(upstream, local, &catalog, [1u8; 32], true).unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut expected = upstream_payload;
        expected.extend_from_slice(b"byok-tail");
        assert_eq!(&body[5..], expected);
    }

    #[tokio::test]
    async fn merge_usable_models_fails_open_on_unknown_connect_flags() {
        let catalog = super::super::official_catalog::OfficialCatalog::new();
        let upstream_body = Bytes::from(vec![0x04, 0, 0, 0, 2, 0x0a, 0x7b]);
        let upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers: Default::default(),
            body: upstream_body.clone(),
        };
        let response =
            merge_usable_models(upstream, vec![9, 8, 7], &catalog, [1u8; 32], true).unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body, upstream_body);
    }

    #[tokio::test]
    async fn usable_models_replays_persisted_official_catalog_on_5xx_and_evicts_on_401_or_403() {
        assert!(!super::super::official_catalog::has_usable_models(
            b"\x0a\x00"
        ));

        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory
            .path()
            .join("cache")
            .join("cursor-available-models.pb");
        let official_payload = UsableModelsAddition {
            models: vec![agent::ModelDetails {
                model_id: "claude-4-sonnet".into(),
                display_name: "Claude 4 Sonnet".into(),
                ..Default::default()
            }],
        }
        .encode_to_vec();

        let first_run = super::super::official_catalog::OfficialCatalog::with_cache_path(Some(
            cache_path.clone(),
        ));
        let ok_upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers: Default::default(),
            body: Bytes::copy_from_slice(&official_payload),
        };
        merge_usable_models(
            ok_upstream,
            b"old-byok".to_vec(),
            &first_run,
            [1u8; 32],
            true,
        )
        .unwrap();

        let restarted = super::super::official_catalog::OfficialCatalog::with_cache_path(Some(
            cache_path.clone(),
        ));
        // Transient 503 replays persisted official usable models merged with live BYOK models.
        let transient = proxy::BufferedResponse {
            status: StatusCode::SERVICE_UNAVAILABLE,
            headers: Default::default(),
            body: Bytes::new(),
        };
        let replayed =
            merge_usable_models(transient, b"new-byok".to_vec(), &restarted, [1u8; 32], true)
                .unwrap();
        let replayed_body = axum::body::to_bytes(replayed.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut expected = official_payload.clone();
        expected.extend_from_slice(b"new-byok");
        assert_eq!(replayed_body.as_ref(), expected.as_slice());

        // Non-transient 400 passes through rather than masking protocol errors with cached 200.
        let bad_req = proxy::BufferedResponse {
            status: StatusCode::BAD_REQUEST,
            headers: Default::default(),
            body: Bytes::from_static(b"bad-req"),
        };
        let passed =
            merge_usable_models(bad_req, b"local-only".to_vec(), &restarted, [1u8; 32], true)
                .unwrap();
        assert_eq!(passed.status(), StatusCode::BAD_REQUEST);

        // Different account token does not receive another account's cached catalog.
        let other = fallback_usable_models(&restarted, [2u8; 32], b"local-only".to_vec());
        let other_body = axum::body::to_bytes(other.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(other_body.as_ref(), b"local-only");

        // 401/403 passes through for real auth, serves local-only when unauthenticated,
        // and evicts memory + disk cache so subsequent 503 cannot replay revoked models.
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            restarted.remember_usable_models_payload([1u8; 32], &official_payload);
            let rejected = proxy::BufferedResponse {
                status,
                headers: Default::default(),
                body: Bytes::from_static(b"auth-denied"),
            };
            let resp = merge_usable_models(
                rejected,
                b"local-only".to_vec(),
                &restarted,
                [1u8; 32],
                true,
            )
            .unwrap();
            assert_eq!(resp.status(), status);
            assert!(restarted.cached_usable_models_payload([1u8; 32]).is_none());

            let after_restart = super::super::official_catalog::OfficialCatalog::with_cache_path(
                Some(cache_path.clone()),
            );
            assert!(after_restart
                .cached_usable_models_payload([1u8; 32])
                .is_none());

            let unauth_rejected = proxy::BufferedResponse {
                status,
                headers: Default::default(),
                body: Bytes::new(),
            };
            let local_resp = merge_usable_models(
                unauth_rejected,
                b"local-only".to_vec(),
                &restarted,
                [1u8; 32],
                false,
            )
            .unwrap();
            assert_eq!(local_resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(local_resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(body.as_ref(), b"local-only");
        }
    }

    #[tokio::test]
    async fn available_models_evicts_cache_on_401_and_403_and_passes_through_400() {
        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory
            .path()
            .join("cache")
            .join("cursor-available-models.pb");
        let catalog = super::super::official_catalog::OfficialCatalog::with_cache_path(Some(
            cache_path.clone(),
        ));
        let official_payload = AvailableModelsAddition {
            composer_model_config: None,
            model_names: vec!["claude-4-sonnet".into()],
            models: vec![AvailableModel {
                name: "claude-4-sonnet".into(),
                default_on: true,
                supports_agent: Some(true),
                ..Default::default()
            }],
        }
        .encode_to_vec();
        catalog.remember_available_models_payload([1u8; 32], &official_payload);

        let bad_req = proxy::BufferedResponse {
            status: StatusCode::BAD_REQUEST,
            headers: Default::default(),
            body: Bytes::from_static(b"bad-req"),
        };
        let passed = merge_available_models(
            bad_req,
            b"local-only".to_vec(),
            &catalog,
            [1u8; 32],
            &Default::default(),
            true,
        )
        .unwrap();
        assert_eq!(passed.status(), StatusCode::BAD_REQUEST);

        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            catalog.remember_available_models_payload([1u8; 32], &official_payload);
            let rejected = proxy::BufferedResponse {
                status,
                headers: Default::default(),
                body: Bytes::from_static(b"auth-denied"),
            };
            let resp = merge_available_models(
                rejected,
                b"local-only".to_vec(),
                &catalog,
                [1u8; 32],
                &Default::default(),
                true,
            )
            .unwrap();
            assert_eq!(resp.status(), status);
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(body.as_ref(), b"auth-denied");
            assert!(catalog.cached_available_models_payload([1u8; 32]).is_none());
            let after_restart = super::super::official_catalog::OfficialCatalog::with_cache_path(
                Some(cache_path.clone()),
            );
            assert!(after_restart
                .cached_available_models_payload([1u8; 32])
                .is_none());
        }
    }

    #[tokio::test]
    async fn available_models_replays_persisted_official_catalog_with_fresh_byok_models() {
        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory
            .path()
            .join("cache")
            .join("cursor-available-models.pb");
        let official_payload = AvailableModelsAddition {
            composer_model_config: None,
            model_names: vec!["claude-4-sonnet".into()],
            models: vec![AvailableModel {
                name: "claude-4-sonnet".into(),
                default_on: true,
                supports_agent: Some(true),
                ..Default::default()
            }],
        }
        .encode_to_vec();

        let first_run = super::super::official_catalog::OfficialCatalog::with_cache_path(Some(
            cache_path.clone(),
        ));
        let ok_upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers: Default::default(),
            body: Bytes::copy_from_slice(&official_payload),
        };
        merge_available_models(
            ok_upstream,
            b"old-byok".to_vec(),
            &first_run,
            [1u8; 32],
            &Default::default(),
            true,
        )
        .unwrap();

        let restarted =
            super::super::official_catalog::OfficialCatalog::with_cache_path(Some(cache_path));
        for catalog in [&first_run, &restarted] {
            let other_account =
                fallback_available_models(catalog, [2; 32], &Default::default(), Vec::new(), true);
            assert!(other_account.is_err());
            assert!(!catalog.is_official_slug([2u8; 32], "claude-4-sonnet"));
        }
        let rejected = proxy::BufferedResponse {
            status: StatusCode::SERVICE_UNAVAILABLE,
            headers: Default::default(),
            body: Bytes::new(),
        };
        let response = merge_available_models(
            rejected,
            b"new-byok".to_vec(),
            &restarted,
            [1u8; 32],
            &Default::default(),
            true,
        )
        .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut expected = official_payload;
        expected.extend_from_slice(b"new-byok");
        assert_eq!(body.as_ref(), expected.as_slice());
        assert!(first_run.is_official_slug([1u8; 32], "claude-4-sonnet"));
        // Serving the persisted catalog also seeds `buckets.available` so subsequent RunSSE /
        // Tier-2 TLV routing and BYOK task_catalog immediately recognize served official slugs.
        assert!(restarted.is_official_slug([1u8; 32], "claude-4-sonnet"));
    }

    #[tokio::test]
    async fn available_models_refuses_partial_catalog_for_real_auth_without_cache_but_allows_local()
    {
        let catalog = super::super::official_catalog::OfficialCatalog::new();
        let local = b"local-only".to_vec();
        assert!(fallback_available_models(
            &catalog,
            [2; 32],
            &Default::default(),
            local.clone(),
            true
        )
        .is_err());

        let local_ok =
            fallback_available_models(&catalog, [0; 32], &Default::default(), local, false)
                .unwrap();
        let body = axum::body::to_bytes(local_ok.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"local-only");
    }

    #[test]
    fn gemini_models_are_filtered_from_default_model_and_nudge() {
        let mut gemini = model();
        gemini.model_hash = "gemini-hash".into();
        gemini.model_type = ModelType::Gemini;
        let models = vec![model(), gemini];

        assert!(default_model_details(&models, Some("gemini-hash")).is_none());
        assert!(default_model_response(&models, Some("gemini-hash"))
            .model
            .is_empty());
        assert_eq!(
            default_model_nudge_response(&models).models_with_no_default_switch,
            vec!["local-model-hash"]
        );
    }

    #[tokio::test]
    async fn usable_models_filters_gemini_and_default_model_forwards_non_local_when_unset() {
        use crate::network::NetworkClients;
        use axum::routing::post;
        use axum::Router;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            dir.path().join("model_catalog.db").display()
        ))
        .await
        .unwrap();
        let openai_input: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
            "type": "openai", "display_name": "Agent Model", "base_url": "https://example.invalid",
            "api_key": "k", "tooltip_data": "Agent", "model_id": "gpt-agent"
        }))
        .unwrap();
        let gemini_input: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
            "type": "gemini", "display_name": "Text Only", "base_url": "https://example.invalid",
            "api_key": "k", "tooltip_data": "Gemini", "model_id": "gemini-text"
        }))
        .unwrap();
        let openai = store.create_model(&openai_input).await.unwrap();
        let gemini = store.create_model(&gemini_input).await.unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/aiserver.v1.AiService/GetDefaultModel",
                    post(|| async { (StatusCode::OK, "upstream-default") }),
                )
                .route(
                    "/agent.v1.AgentService/GetDefaultModelForCli",
                    post(|| async { (StatusCode::OK, "upstream-cli-default") }),
                );
            axum::serve(listener, app).await.unwrap();
        });
        let proxy = CursorProxy::with_upstream(NetworkClients::new(store.clone()), upstream_url);

        // Local GetUsableModels omits Gemini.
        let usable_req = Request::post("/agent.v1.AgentService/GetUsableModels")
            .header(
                header::AUTHORIZATION,
                crate::local_app::local_cursor_authorization(),
            )
            .body(Body::from(b"request-body".to_vec()))
            .unwrap();
        let usable_resp = usable_models(
            State(store.clone()),
            Extension(proxy.clone()),
            Extension(super::super::official_catalog::OfficialCatalog::new()),
            usable_req,
        )
        .await
        .unwrap();
        let usable_body = axum::body::to_bytes(usable_resp.into_body(), 65536)
            .await
            .unwrap();
        let decoded = UsableModelsAddition::decode(usable_body).unwrap();
        assert_eq!(decoded.models.len(), 1);
        assert_eq!(decoded.models[0].model_id, openai.model_hash);
        assert_ne!(decoded.models[0].model_id, gemini.model_hash);

        // Non-local GetDefaultModel / GetDefaultModelForCli forward when no local default is set.
        let def_req = Request::post("/aiserver.v1.AiService/GetDefaultModel")
            .header(header::AUTHORIZATION, "Bearer official-token")
            .body(Body::empty())
            .unwrap();
        let def_resp = default_model(State(store.clone()), Extension(proxy.clone()), def_req)
            .await
            .unwrap();
        assert_eq!(
            axum::body::to_bytes(def_resp.into_body(), 1024)
                .await
                .unwrap(),
            "upstream-default"
        );

        let cli_req = Request::post("/agent.v1.AgentService/GetDefaultModelForCli")
            .header(header::AUTHORIZATION, "Bearer official-token")
            .body(Body::empty())
            .unwrap();
        let cli_resp = default_model_for_cli(State(store.clone()), Extension(proxy), cli_req)
            .await
            .unwrap();
        assert_eq!(
            axum::body::to_bytes(cli_resp.into_body(), 1024)
                .await
                .unwrap(),
            "upstream-cli-default"
        );

        server.abort();
        store.close().await;
    }
}
