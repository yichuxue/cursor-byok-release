mod images;
pub(crate) mod tools;

use serde_json::{json, Value};
use url::Url;

use crate::{Error, Result};

pub(crate) use images::{validate_images, ImageBudget};

pub(crate) fn json_object_options() -> Value {
    json!({"responseMimeType":"application/json","responseJsonSchema":{"type":"object"}})
}

pub(crate) fn json_object(model: &super::ModelSpec) -> bool {
    model.extra_params.get("responseMimeType").is_some()
        && model.extra_params == json_object_options()
}

fn service_url(base_url: &str) -> Result<Url> {
    let url = Url::parse(&super::normalize_request_url(base_url)?)
        .map_err(|_| Error::Config("invalid Gemini service URL".into()))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(Error::Config(
            "Gemini URLs cannot contain credentials or fragments".into(),
        ));
    }
    Ok(url)
}

pub(crate) fn discovery_url(base_url: &str) -> Result<Url> {
    let mut url = service_url(base_url)?;
    let path = url.path().trim_end_matches('/');
    let (path, streaming_endpoint) = if let Some((prefix, model)) = path.rsplit_once("/models/") {
        let (model, method) = model
            .rsplit_once(':')
            .ok_or_else(|| Error::Config("unsupported Gemini inference endpoint".into()))?;
        if model.is_empty()
            || model.contains('/')
            || !matches!(method, "generateContent" | "streamGenerateContent")
        {
            return Err(Error::Config(
                "unsupported Gemini inference endpoint".into(),
            ));
        }
        (prefix.to_owned(), method == "streamGenerateContent")
    } else if let Some(prefix) = path.strip_suffix("/models") {
        (prefix.to_owned(), false)
    } else {
        (path.to_owned(), false)
    };
    if url.query().is_some() && (!streaming_endpoint || url.query() != Some("alt=sse")) {
        return Err(Error::Config(
            "Gemini discovery URLs only accept alt=sse on a streaming model endpoint".into(),
        ));
    }
    url.set_query(None);
    let version = path.rsplit('/').next().unwrap_or_default();
    let path = if matches!(version, "v1" | "v1beta") {
        format!("{path}/models")
    } else {
        format!("{path}/v1beta/models")
    };
    url.set_path(&path);
    Ok(url)
}

pub(crate) fn request_url(base_url: &str, model_id: &str, full: bool) -> Result<String> {
    if model_id.is_empty()
        || matches!(model_id, "." | "..")
        || model_id.chars().any(char::is_control)
    {
        return Err(Error::Config("invalid Gemini model identity".into()));
    }
    let mut url = if full {
        service_url(base_url)?
    } else {
        if service_url(base_url)?
            .path_segments()
            .is_some_and(|segments| segments.into_iter().any(|segment| segment == "models"))
        {
            return Err(Error::Config(
                "Gemini service base URL cannot contain a model endpoint".into(),
            ));
        }
        let mut url = discovery_url(base_url)?;
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| Error::Config("invalid Gemini URL path".into()))?;
        segments.push(&format!("{model_id}:streamGenerateContent"));
        drop(segments);
        url
    };
    let streaming = validate_endpoint(&url, model_id)?;
    if streaming && url.query().is_none() {
        url.set_query(Some("alt=sse"));
    }
    Ok(url.into())
}

pub(crate) fn validate_endpoint(url: &Url, model_id: &str) -> Result<bool> {
    service_url(url.as_str())?;
    let segment = url
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .ok_or_else(|| Error::Config("Gemini URL requires a model endpoint".into()))?;
    let streaming = if segment.ends_with(":streamGenerateContent") {
        true
    } else if segment.ends_with(":generateContent") {
        false
    } else {
        return Err(Error::Config(
            "Gemini requires generateContent or streamGenerateContent".into(),
        ));
    };
    let mut expected = Url::parse("https://gemini.invalid/models/").expect("static URL");
    expected
        .path_segments_mut()
        .expect("hierarchical URL")
        .pop_if_empty()
        .push(&format!(
            "{model_id}:{}",
            if streaming {
                "streamGenerateContent"
            } else {
                "generateContent"
            }
        ));
    let expected = expected
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .expect("model segment");
    if segment != expected
        || !url
            .path()
            .rsplit_once('/')
            .is_some_and(|(prefix, _)| prefix.ends_with("/models"))
    {
        return Err(Error::Config(
            "Gemini URL model differs from the selected model".into(),
        ));
    }
    if url.query().is_some() && (!streaming || url.query() != Some("alt=sse")) {
        return Err(Error::Config(
            "Gemini inference URLs only accept alt=sse for streaming".into(),
        ));
    }
    Ok(streaming)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_the_model_and_preserves_service_prefix_and_version() {
        for (base, prefix) in [
            ("https://provider.invalid", "v1beta"),
            ("https://provider.invalid/proxy/v1beta/", "proxy/v1beta"),
            (
                "https://provider.invalid/models-proxy",
                "models-proxy/v1beta",
            ),
            ("https://provider.invalid/v1", "v1"),
        ] {
            assert_eq!(request_url(base, "gemini/a?b#c", false).unwrap(),
                format!("https://provider.invalid/{prefix}/models/gemini%2Fa%3Fb%23c:streamGenerateContent?alt=sse"));
        }
    }

    #[test]
    fn full_urls_pin_the_model_and_never_accept_query_credentials() {
        for method in ["generateContent", "streamGenerateContent"] {
            let url = format!("https://provider.invalid/v1beta/models/gemini-test:{method}");
            assert!(request_url(&url, "gemini-test", true).is_ok());
            assert!(request_url(&url, "other", true).is_err());
            assert!(request_url(&format!("{url}?key=synthetic"), "gemini-test", true).is_err());
        }
        for url in [
            "https://user:synthetic@provider.invalid/v1beta",
            "https://provider.invalid/v1beta?key=synthetic",
            "https://provider.invalid/v1beta#fragment",
        ] {
            assert!(request_url(url, "gemini-test", false).is_err());
        }
        for model in ["", ".", "..", "gemini\nmodel"] {
            assert!(request_url("https://provider.invalid", model, false).is_err());
        }
    }

    #[test]
    fn discovery_accepts_only_the_exact_stream_query_on_full_model_endpoints() {
        for endpoint in [
            "gemini-test:generateContent",
            "gemini-test:streamGenerateContent",
            "gemini-test:streamGenerateContent?alt=sse",
        ] {
            assert_eq!(
                discovery_url(&format!(
                    "https://provider.invalid/proxy/v1/models/{endpoint}"
                ))
                .unwrap()
                .as_str(),
                "https://provider.invalid/proxy/v1/models"
            );
        }
        for endpoint in [
            "?alt=sse",
            "/models/gemini-test:generateContent?alt=sse",
            "/models/gemini-test:streamGenerateContent?alt=sse&alt=sse",
            "/models/gemini-test:streamGenerateContent?key=contract-key",
            "/models/gemini-test:streamGenerateContent?alt=sse&other=value",
            "/models/gemini-test:streamGenerateContent?alt=json",
            "/models/:streamGenerateContent?alt=sse",
            "/models/nested/gemini-test:streamGenerateContent?alt=sse",
        ] {
            assert!(discovery_url(&format!("https://provider.invalid/v1beta{endpoint}")).is_err());
        }
    }
}
