mod request;
mod response;
#[cfg(test)]
mod tests;

use async_stream::try_stream;
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::{config::ProviderConfig, model::ModelInvocation, Error};

use super::{
    attempt::{bounded_response, response_events, send_once, Attempt},
    provider_event_error, CallRecorder, ModelEvent, Provider, ProviderStream,
};

pub(crate) use response::gemini_usage;

pub struct GeminiProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl GeminiProvider {
    pub fn new(client: reqwest::Client, config: ProviderConfig) -> Self {
        Self {
            client,
            config,
            recorder: None,
        }
    }

    pub fn with_recorder(mut self, recorder: Option<CallRecorder>) -> Self {
        self.recorder = recorder;
        self
    }
}

impl Provider for GeminiProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        Box::pin(try_stream! {
            if let Some(recorder) = &recorder { recorder.preparing_request().await; }
            let url = url::Url::parse(&config.request_url)
                .map_err(|_| Error::Config("invalid Gemini request URL".into()))?;
            let streaming = crate::model::gemini::validate_endpoint(&url, &invocation.request.model.model_id)?;
            let mut state = response::ResponseState::new(&invocation.request);
            let body = request::body(invocation.request, &config).await?;
            let recorder = recorder.map(|recorder| recorder.with_request_parameters(&body));
            let mut headers = config.custom_headers.clone();
            headers.remove("x-goog-api-key");
            let attempt = send_once("Gemini", streaming, || client.post(url)
                .headers(headers)
                .header("x-goog-api-key", &config.api_key)
                .json(&body), &cancellation, recorder.as_ref()).await?;
            let Attempt::Response(upstream) = attempt else { return; };
            yield ModelEvent::Start { model_call_id: invocation.call_id };
            if streaming {
                let source = response_events(upstream, recorder.as_ref());
                futures_util::pin_mut!(source);
                loop {
                    let next = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => return,
                        event = source.next() => event,
                    };
                    let Some(event) = next else { break; };
                    let event = event?;
                    let value = super::response_object("Gemini", event.data.as_bytes());
                    if let Some(error) = provider_event_error("Gemini", Some(&event.event), &serde_json::Value::Null) {
                        if let Ok(value) = &value {
                            state.observe_metadata(value, recorder.as_ref()).await?;
                        }
                        Err(error)?;
                    }
                    let value = value?;
                    for event in state.observe(&value, recorder.as_ref()).await? { yield event; }
                }
                for event in state.finish()? { yield event; }
            } else {
                let bytes = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return,
                    bytes = bounded_response(upstream, recorder.as_ref()) => bytes,
                }?;
                let events = async {
                    let value = super::response_object("Gemini", &bytes)?;
                    let mut events = state.observe(&value, recorder.as_ref()).await?;
                    events.extend(state.finish()?);
                    Ok::<_, Error>(events)
                }.await;
                if let Some(recorder) = &recorder {
                    if events.is_ok() { recorder.response_chunk(&bytes).await?; }
                    else { recorder.response_size(bytes.len()).await?; }
                }
                for event in events? { yield event; }
            }
        })
    }
}
