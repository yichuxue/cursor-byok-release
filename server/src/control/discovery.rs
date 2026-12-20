use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use futures_util::StreamExt;
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    StatusCode, Url,
};
use serde_json::Value;

use crate::{
    model::ProviderType,
    network::NetworkClients,
    store::{ModelBinding, Store},
    Error, Result,
};

#[cfg(test)]
mod tests;

const TIMEOUT: Duration = Duration::from_secs(15);
const PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PAGES: usize = 100;
const MAX_MODELS: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub id: String,
    pub context_window_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub image_input: Option<bool>,
}

#[derive(Clone, Copy)]
pub(super) enum SavedSource<'a> {
    Draft(&'a Store, &'a str, &'a str),
    Model(&'a Store, &'a ModelBinding),
}

pub(super) async fn models(
    clients: &NetworkClients,
    protocol: ProviderType,
    base_url: &str,
    api_key: &str,
    custom_headers: &Value,
    source: Option<SavedSource<'_>>,
) -> Result<Vec<DiscoveredModel>> {
    let client = clients.provider_client(TIMEOUT).await?;
    tokio::time::timeout(
        TIMEOUT,
        fetch(&client, protocol, base_url, api_key, custom_headers, source),
    )
    .await
    .map_err(|_| Error::Provider("model discovery timed out".into()))?
}

async fn fetch(
    client: &reqwest::Client,
    protocol: ProviderType,
    base_url: &str,
    api_key: &str,
    custom_headers: &Value,
    source: Option<SavedSource<'_>>,
) -> Result<Vec<DiscoveredModel>> {
    let (mut endpoint, mut alternate) = match protocol {
        ProviderType::Gemini => (crate::model::gemini::discovery_url(base_url)?, None),
        ProviderType::OpenAiChat | ProviderType::OpenAiResponses | ProviderType::Anthropic => {
            endpoints(base_url)?
        }
    };
    let headers = headers(protocol, api_key, custom_headers)?;
    let mut token = None::<String>;
    let mut seen = HashSet::new();
    let mut models = BTreeMap::<String, Declarations>::new();
    loop {
        let mut url = endpoint.clone();
        let pagination = match protocol {
            ProviderType::Gemini => Some(("pageSize", "1000", "pageToken")),
            ProviderType::Anthropic => Some(("limit", "100", "after_id")),
            _ => None,
        };
        if let Some((limit, value, cursor)) = pagination {
            url.query_pairs_mut().append_pair(limit, value);
            if let Some(token) = &token {
                url.query_pairs_mut().append_pair(cursor, token);
            }
        }
        let response = send(client.get(url).headers(headers.clone()), source).await?;
        if response.status() == StatusCode::NOT_FOUND && token.is_none() {
            if let Some(url) = alternate.take() {
                endpoint = url;
                continue;
            }
        }
        let body = page(response).await?;
        let entries = model_entries(protocol, &body)
            .ok_or_else(|| Error::Provider("model discovery is missing its models array".into()))?;
        for model in entries {
            let Some(id) = model_id(protocol, model) else {
                continue;
            };
            if !id.trim().is_empty()
                && id.len() <= 512
                && !id.chars().any(char::is_control)
                && (api_key.is_empty() || !id.contains(api_key))
            {
                models
                    .entry(id.to_owned())
                    .or_default()
                    .observe(protocol, model);
                if models.len() > MAX_MODELS {
                    return Err(Error::Provider(
                        "model discovery exceeds its model limit".into(),
                    ));
                }
            }
        }
        let next = match protocol {
            ProviderType::Gemini => match body.get("nextPageToken") {
                None | Some(Value::Null) => break,
                Some(Value::String(value)) if value.is_empty() => break,
                value => value,
            },
            ProviderType::Anthropic => match body.get("has_more") {
                None | Some(Value::Bool(false)) => break,
                Some(Value::Bool(true)) => body.get("last_id"),
                _ => None,
            },
            _ => break,
        };
        let next = next
            .and_then(Value::as_str)
            .filter(|value| {
                !value.trim().is_empty()
                    && value.len() <= 4096
                    && !value.chars().any(char::is_control)
                    && (api_key.is_empty() || !value.contains(api_key))
                    && seen.insert((*value).to_owned())
            })
            .ok_or_else(|| {
                Error::Provider("model discovery returned an invalid or repeated page token".into())
            })?;
        if seen.len() >= MAX_PAGES {
            return Err(Error::Provider(
                "model discovery exceeds its page limit".into(),
            ));
        }
        token = Some(next.to_owned());
    }
    Ok(models
        .into_iter()
        .map(|(id, declarations)| declarations.into_model(id))
        .collect())
}

async fn send(
    request: reqwest::RequestBuilder,
    source: Option<SavedSource<'_>>,
) -> Result<reqwest::Response> {
    let permission = match source {
        Some(SavedSource::Draft(store, id, revision)) => {
            store.authorize_draft(id, revision).await?
        }
        Some(SavedSource::Model(store, binding)) => store.authorize_discovery(binding).await?,
        None => return request.send().await.map_err(network_error),
    };
    let mut sending = std::pin::pin!(request.send());
    let first_poll = futures_util::poll!(sending.as_mut());
    drop(permission);
    match first_poll {
        std::task::Poll::Ready(response) => response,
        std::task::Poll::Pending => sending.await,
    }
    .map_err(network_error)
}

fn endpoints(base_url: &str) -> Result<(Url, Option<Url>)> {
    let mut url =
        Url::parse(base_url).map_err(|_| Error::Config("invalid model request URL".into()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Config(
            "model discovery URL cannot contain credentials".into(),
        ));
    }
    url.set_query(None);
    let path = url.path().trim_end_matches('/');
    let tail = path.rsplit('/').next().unwrap_or_default();
    if matches!(tail.to_ascii_lowercase().as_str(), "model" | "models") {
        return Ok((url, None));
    }
    let mut alternate = None;
    let primary = if let Some(prefix) = [
        "/chat/completions",
        "/responses",
        "/messages",
        "/completions",
    ]
    .iter()
    .find_map(|suffix| path.strip_suffix(suffix))
    {
        format!("{prefix}/models")
    } else if tail.strip_prefix('v').is_some_and(|version| {
        !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
    }) {
        format!("{path}/models")
    } else {
        let mut unversioned = url.clone();
        unversioned.set_path(&format!("{path}/models"));
        alternate = Some(unversioned);
        format!("{path}/v1/models")
    };
    url.set_path(&primary);
    Ok((url, alternate))
}

fn headers(protocol: ProviderType, api_key: &str, custom: &Value) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    let custom = custom
        .as_object()
        .ok_or_else(|| Error::Config("custom headers must be an object".into()))?;
    let invalid = || Error::Config("invalid model discovery header".into());
    for (name, value) in custom {
        if name.eq_ignore_ascii_case("user-agent") || crate::model::is_sensitive_header(name) {
            continue;
        }
        let name = HeaderName::try_from(name).map_err(|_| invalid())?;
        let mut value =
            HeaderValue::try_from(value.as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    if protocol == ProviderType::Anthropic {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    if !api_key.is_empty() || protocol == ProviderType::Gemini {
        let (name, value) = match protocol {
            ProviderType::Gemini => ("x-goog-api-key", api_key.to_owned()),
            ProviderType::Anthropic => ("x-api-key", api_key.to_owned()),
            _ => ("authorization", format!("Bearer {api_key}")),
        };
        let mut value = HeaderValue::try_from(value).map_err(|_| invalid())?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(headers)
}

fn network_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Provider("model discovery timed out".into())
    } else {
        Error::Provider("model discovery transport failed".into())
    }
}

async fn page(response: reqwest::Response) -> Result<Value> {
    if !response.status().is_success() {
        return Err(Error::Provider(format!(
            "model discovery failed ({})",
            response.status()
        )));
    }
    let mut chunks = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(network_error)?;
        if body.len().saturating_add(chunk.len()) > PAGE_BYTES {
            return Err(Error::Provider(
                "model discovery response exceeds its size limit".into(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|_| Error::Provider("invalid model discovery response".into()))
}

fn model_entries(protocol: ProviderType, body: &Value) -> Option<&[Value]> {
    let entries = if protocol == ProviderType::Gemini {
        body.get("models").and_then(Value::as_array)
    } else {
        body.get("data")
            .and_then(Value::as_array)
            .or_else(|| {
                (protocol == ProviderType::OpenAiResponses)
                    .then(|| body.get("models").and_then(Value::as_array))
                    .flatten()
            })
            .or_else(|| body.as_array())
    };
    entries.map(Vec::as_slice)
}

fn model_id(protocol: ProviderType, model: &Value) -> Option<&str> {
    if protocol == ProviderType::Gemini {
        if !model
            .get("supportedGenerationMethods")?
            .as_array()?
            .iter()
            .any(|method| method == "generateContent")
        {
            return None;
        }
        model.get("name")?.as_str()?.strip_prefix("models/")
    } else {
        let field = |key| {
            model
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        model
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| field("id"))
            .or_else(|| {
                (protocol == ProviderType::OpenAiResponses)
                    .then(|| field("slug"))
                    .flatten()
            })
            .or_else(|| field("name"))
    }
}

#[derive(Default)]
struct Declarations {
    context_window: Declaration<u64>,
    max_input: Declaration<u64>,
    max_output: Declaration<u64>,
    image_input: Declaration<bool>,
}

impl Declarations {
    fn observe(&mut self, protocol: ProviderType, model: &Value) {
        match protocol {
            ProviderType::Gemini => {
                self.max_input
                    .observe(token_limit(&model["inputTokenLimit"]));
                self.max_output
                    .observe(token_limit(&model["outputTokenLimit"]));
            }
            ProviderType::Anthropic => {
                self.max_input
                    .observe(token_limit(&model["max_input_tokens"]));
                self.max_output.observe(token_limit(&model["max_tokens"]));
            }
            ProviderType::OpenAiChat | ProviderType::OpenAiResponses => {
                self.context_window
                    .observe(token_limit(&model["context_length"]));
                self.max_output
                    .observe(token_limit(&model["top_provider"]["max_completion_tokens"]));
                self.image_input
                    .observe(image_input(&model["architecture"]["input_modalities"]));
                if protocol == ProviderType::OpenAiResponses {
                    self.context_window
                        .observe(token_limit(&model["context_window"]));
                    self.image_input
                        .observe(image_input(&model["input_modalities"]));
                }
            }
        }
    }

    fn into_model(self, id: String) -> DiscoveredModel {
        DiscoveredModel {
            id,
            context_window_tokens: self.context_window.value(),
            max_input_tokens: self.max_input.value(),
            max_output_tokens: self.max_output.value(),
            image_input: self.image_input.value(),
        }
    }
}

#[derive(Default)]
enum Declaration<Field> {
    #[default]
    Missing,
    Known(Field),
    Conflict,
}

impl<Field: Eq> Declaration<Field> {
    fn observe(&mut self, value: Option<Field>) {
        let Some(value) = value else { return };
        match self {
            Self::Missing => *self = Self::Known(value),
            Self::Known(previous) if *previous != value => *self = Self::Conflict,
            _ => {}
        }
    }

    fn value(self) -> Option<Field> {
        match self {
            Self::Known(value) => Some(value),
            Self::Missing | Self::Conflict => None,
        }
    }
}

fn token_limit(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .filter(|tokens| (1..=i32::MAX as u64).contains(tokens))
}

fn image_input(modalities: &Value) -> Option<bool> {
    let modalities = modalities.as_array()?;
    let mut image = false;
    for modality in modalities {
        match modality.as_str()? {
            "image" => image = true,
            "text" | "audio" | "video" | "file" | "pdf" => {}
            _ => return None,
        }
    }
    (!modalities.is_empty()).then_some(image)
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn responses_discovery_falls_back_past_null_data_and_blank_ids() {
        let payload = json!({
            "data": null,
            "models": [
                {"id": null, "slug": "gpt-5.4", "context_window": 1_048_576},
                {"id": "", "slug": "gpt-5.4-mini"},
                {"id": "   ", "slug": "gpt-5.4-nano", "input_modalities": ["text", "image"]},
                {"id": null, "name": "named-fallback"}
            ]
        });
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move || {
                let payload = payload.clone();
                async move { axum::Json(payload) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let models = fetch(
            &client,
            ProviderType::OpenAiResponses,
            &base_url,
            "draft-key",
            &json!({}),
            None,
        )
        .await
        .unwrap();
        server.abort();

        assert_eq!(
            models,
            vec![
                DiscoveredModel {
                    id: "gpt-5.4".into(),
                    context_window_tokens: Some(1_048_576),
                    max_input_tokens: None,
                    max_output_tokens: None,
                    image_input: None,
                },
                DiscoveredModel {
                    id: "gpt-5.4-mini".into(),
                    context_window_tokens: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    image_input: None,
                },
                DiscoveredModel {
                    id: "gpt-5.4-nano".into(),
                    context_window_tokens: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    image_input: Some(true),
                },
                DiscoveredModel {
                    id: "named-fallback".into(),
                    context_window_tokens: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    image_input: None,
                },
            ]
        );
    }

    #[test]
    fn responses_single_entry_conflicting_declarations_resolve_to_none() {
        let mut conflicting = Declarations::default();
        conflicting.observe(
            ProviderType::OpenAiResponses,
            &json!({
                "slug": "gpt-5.4",
                "context_length": 128_000,
                "context_window": 1_048_576,
                "architecture": {"input_modalities": ["text", "image"]},
                "input_modalities": ["text"]
            }),
        );
        assert_eq!(
            conflicting.into_model("gpt-5.4".into()),
            DiscoveredModel {
                id: "gpt-5.4".into(),
                context_window_tokens: None,
                max_input_tokens: None,
                max_output_tokens: None,
                image_input: None,
            }
        );

        let mut agreeing = Declarations::default();
        agreeing.observe(
            ProviderType::OpenAiResponses,
            &json!({
                "slug": "gpt-5.4",
                "context_length": 1_048_576,
                "context_window": 1_048_576,
                "architecture": {"input_modalities": ["text", "image"]},
                "input_modalities": ["image"]
            }),
        );
        assert_eq!(
            agreeing.into_model("gpt-5.4".into()),
            DiscoveredModel {
                id: "gpt-5.4".into(),
                context_window_tokens: Some(1_048_576),
                max_input_tokens: None,
                max_output_tokens: None,
                image_input: Some(true),
            }
        );

        let mut chat = Declarations::default();
        chat.observe(
            ProviderType::OpenAiChat,
            &json!({
                "id": "gpt-4o",
                "context_length": 128_000,
                "context_window": 1_048_576,
                "architecture": {"input_modalities": ["text", "image"]},
                "input_modalities": ["text"]
            }),
        );
        assert_eq!(
            chat.into_model("gpt-4o".into()),
            DiscoveredModel {
                id: "gpt-4o".into(),
                context_window_tokens: Some(128_000),
                max_input_tokens: None,
                max_output_tokens: None,
                image_input: Some(true),
            }
        );
    }
}
