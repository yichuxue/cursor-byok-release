use url::Url;

use super::{
    normalize_request_url, ModelType, ProviderType, OPENAI_CHAT_ENDPOINT, OPENAI_RESPONSES_ENDPOINT,
};
use crate::{Error, Result};

pub struct ChannelInput {
    pub id: Option<String>,
    pub name: String,
    pub protocol: ProviderType,
    pub base_url: String,
    pub use_full_url: bool,
    pub api_key: String,
}

pub struct ChannelSummary {
    pub id: String,
    pub revision: String,
    pub has_enabled_grant: bool,
    pub name: String,
    pub protocol: ProviderType,
    pub base_url: String,
    pub use_full_url: bool,
    pub models: Vec<ChannelModel>,
}

pub struct ChannelModel {
    pub id: String,
    pub model: String,
    pub selected: bool,
}

#[derive(Debug)]
pub struct CatalogModel {
    pub model_hash: String,
    pub channel_id: Option<String>,
    pub display_name: String,
    pub model_id: String,
    pub provider_type: ProviderType,
    pub context_window_tokens: Option<u64>,
    pub is_default: bool,
    pub origin: Option<String>,
    pub test_version: String,
}

impl ChannelInput {
    pub fn validate(&mut self) -> Result<()> {
        self.base_url = normalize_request_url(&self.base_url)?;
        let url =
            Url::parse(&self.base_url).map_err(|_| Error::Config("invalid channel URL".into()))?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Config(
                "unexpected channel URL credentials, query, or fragment".into(),
            ));
        }
        if !self.use_full_url && is_endpoint_url(url.path()) {
            return Err(Error::Config(
                "channel URL must be a service base URL, not a complete model or inference endpoint".into(),
            ));
        }
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() {
            self.name = url[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
        }
        self.api_key = self.api_key.trim().to_owned();
        self.protocol.channel_endpoint()?;
        Ok(())
    }
}

fn is_endpoint_url(path: &str) -> bool {
    let path = path.trim_end_matches('/').to_ascii_lowercase();
    [
        "/chat/completions",
        "/completions",
        "/responses",
        "/messages",
        "/models",
        "/model",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
        || path.ends_with(":generatecontent")
        || path.ends_with(":streamgeneratecontent")
}

impl ProviderType {
    pub(crate) fn channel_endpoint(self) -> Result<(ModelType, &'static str)> {
        match self {
            Self::OpenAiChat => Ok((ModelType::OpenAi, OPENAI_CHAT_ENDPOINT)),
            Self::OpenAiResponses => Ok((ModelType::OpenAi, OPENAI_RESPONSES_ENDPOINT)),
            Self::Anthropic => Ok((ModelType::Anthropic, "")),
            Self::Gemini => Ok((ModelType::Gemini, "")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(base_url: &str, use_full_url: bool) -> ChannelInput {
        ChannelInput {
            id: None,
            name: String::new(),
            protocol: ProviderType::OpenAiChat,
            base_url: base_url.into(),
            use_full_url,
            api_key: String::new(),
        }
    }

    #[test]
    fn rejects_discovery_and_inference_endpoints_for_base_urls() {
        for endpoint in [
            "https://provider.example/v1/models",
            "https://provider.example/api/models/",
            "https://provider.example/v1/chat/completions",
            "https://provider.example/v4/completions/",
            "https://provider.example/api/v1/responses",
            "https://provider.example/anthropic/v1/messages/",
        ] {
            assert!(input(endpoint, false).validate().is_err(), "{endpoint}");
        }
    }

    #[test]
    fn accepts_service_prefixes_and_explicit_full_urls() {
        for base_url in [
            "https://provider.example",
            "https://provider.example/api/paas/v4",
            "https://provider.example/custom/v3/",
        ] {
            assert!(input(base_url, false).validate().is_ok(), "{base_url}");
        }
        for endpoint in [
            "https://provider.example/v1/chat/completions",
            "https://provider.example/v1/messages",
            "https://provider.example/v1/models",
        ] {
            assert!(input(endpoint, true).validate().is_ok(), "{endpoint}");
        }
    }
}
