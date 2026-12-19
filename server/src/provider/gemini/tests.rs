use std::io::Cursor;

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{ImageFormat, RgbImage};
use serde_json::json;

use super::{
    request,
    response::{gemini_usage, ResponseState},
};
use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{
        ContentPart, ModelLatency, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, ProviderReplayState, Role, ToolDefinition,
    },
    provider::{FinishReason, ModelEvent},
};

fn request() -> ModelRequest {
    ModelRequest {
        prompt: PromptSpec {
            instructions: "Stable instructions".into(),
            tools: vec![],
        },
        model: ModelSpec::new("gemini-test"),
        history: vec![message("first", Role::User, "first")],
    }
}

fn message(id: &str, role: Role, text: &str) -> ProjectedMessage {
    ProjectedMessage {
        message_id: id.into(),
        role,
        content: ProjectedContent::Parts(vec![ContentPart::Text { text: text.into() }]),
    }
}

fn config() -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::Gemini,
        request_url:
            "https://provider.invalid/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
                .into(),
        api_key: "contract-key".into(),
        custom_headers: Default::default(),
        max_output_tokens: Some(100),
        request_timeout: std::time::Duration::from_secs(1),
        allowed_body_fields: None,
    }
}

fn png() -> Vec<u8> {
    let mut buffer = Cursor::new(Vec::new());
    RgbImage::new(1, 1)
        .write_to(&mut buffer, ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}

#[tokio::test]
async fn serialization_preserves_every_history_message_and_the_prefix() {
    let mut request = request();
    let ProjectedContent::Parts(parts) = &mut request.history[0].content else {
        unreachable!()
    };
    let data = png();
    parts.push(ContentPart::Image {
        mime_type: "image/png".into(),
        data: data.clone(),
    });
    let first = request::body(request.clone(), &config()).await.unwrap();
    assert_eq!(
        first["contents"][0]["parts"][1],
        json!({"inlineData":{"mimeType":"image/png","data":STANDARD.encode(data)}})
    );
    request
        .history
        .push(message("second", Role::Assistant, "second"));
    request.history.push(message("third", Role::User, "third"));
    request
        .history
        .push(message("fourth", Role::User, "fourth"));
    request.model.max_output_tokens = Some(50);
    let second = request::body(request, &config()).await.unwrap();
    let initial = first["contents"].as_array().unwrap();
    assert_eq!(
        initial,
        &second["contents"].as_array().unwrap()[..initial.len()]
    );
    assert_eq!(first["systemInstruction"], second["systemInstruction"]);
    assert_eq!(second["contents"].as_array().unwrap().len(), 4);
    assert_eq!(second["contents"][1]["role"], "model");
    assert_eq!(second["contents"][2]["role"], "user");
    assert_eq!(second["contents"][3]["role"], "user");
    assert_eq!(first["generationConfig"]["maxOutputTokens"], 100);
    assert_eq!(second["generationConfig"]["maxOutputTokens"], 50);
}

#[tokio::test]
async fn unsupported_canonical_inputs_are_rejected_before_http_construction() {
    let base = request();
    let mut variants = Vec::new();
    let mut request = base.clone();
    request.prompt.tools.push(ToolDefinition {
        name: "lookup".into(),
        description: String::new(),
        parameters: json!({}),
    });
    variants.push(request);
    let mut request = base.clone();
    request.model.reasoning.enabled = true;
    variants.push(request);
    let mut request = base.clone();
    request.model.reasoning.suppress_default = true;
    variants.push(request);
    let mut request = base.clone();
    request.model.reasoning.effort = Some("high".into());
    variants.push(request);
    let mut request = base.clone();
    request.model.latency = ModelLatency::Fast;
    variants.push(request);
    let mut request = base.clone();
    request.model.latency = ModelLatency::FastDisabled;
    variants.push(request);
    let mut request = base.clone();
    request.model.extra_params = json!({"temperature":0.2});
    variants.push(request);
    let mut request = base.clone();
    request.model.supports_image_generation = true;
    variants.push(request);
    for (role, mime_type, data) in [
        (Role::Assistant, "image/png", png()),
        (Role::User, "image/jpeg", png()),
        (Role::User, "image/png", Vec::new()),
        (Role::User, "image/png", vec![0]),
    ] {
        let mut request = base.clone();
        request.history[0].role = role;
        request.history[0].content = ProjectedContent::Parts(vec![ContentPart::Image {
            mime_type: mime_type.into(),
            data,
        }]);
        variants.push(request);
    }
    let mut request = base.clone();
    request.history.push(ProjectedMessage {
        message_id: "signed".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            text: "answer".into(),
            thinking: String::new(),
            calls: vec![],
            replay_state: Some(ProviderReplayState {
                provider_kind: "unknown".into(),
                value: json!("opaque"),
            }),
        },
    });
    variants.push(request);
    for request in variants {
        assert!(request::body(request, &config()).await.is_err());
    }
    for max in [0, i32::MAX as u64 + 1] {
        let mut request = base.clone();
        request.model.max_output_tokens = Some(max);
        assert!(request::body(request, &config()).await.is_err());
    }
}

#[tokio::test]
async fn terminal_reasons_and_thinking_are_normalized() {
    for (reason, finish) in [
        ("STOP", FinishReason::Stop),
        ("MAX_TOKENS", FinishReason::Length),
    ] {
        let mut state = ResponseState::default();
        let events = state.observe(&json!({"candidates":[{"content":{"parts":[{"text":"consider","thought":true},{"text":"answer"}]},"finishReason":reason}]}), None).await.unwrap();
        assert_eq!(
            events,
            vec![
                ModelEvent::ThinkingStart,
                ModelEvent::ThinkingDelta("consider".into()),
                ModelEvent::ThinkingEnd,
                ModelEvent::TextStart,
                ModelEvent::TextDelta("answer".into())
            ]
        );
        assert_eq!(
            state.finish().unwrap(),
            vec![ModelEvent::TextEnd, ModelEvent::Done(finish)]
        );
    }
}

#[tokio::test]
async fn eof_blocked_errors_and_signatures_are_never_silent_successes() {
    let mut state = ResponseState::default();
    state
        .observe(
            &json!({"candidates":[{"content":{"parts":[{"text":"partial"}]}}]}),
            None,
        )
        .await
        .unwrap();
    assert!(state.finish().is_err());
    for response in [
        json!({"error":{"message":"quota error"}}),
        json!({"promptFeedback":{"blockReason":"SAFETY"}}),
        json!({"candidates":[{"finishReason":"SAFETY"}]}),
        json!({"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"","thoughtSignature":"opaque"}]},"finishReason":"STOP"}]}),
        json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup"}}]},"finishReason":"STOP"}]}),
        json!({"candidates":[{"index":0},{"index":1}]}),
        json!({"candidates":[{"index":"0","finishReason":"STOP"}]}),
        json!({"candidates":[{"index":-1,"finishReason":"STOP"}]}),
        json!({"candidates":[{"index":0.0,"finishReason":"STOP"}]}),
        json!({"candidates":[{"index":null,"finishReason":"STOP"}]}),
        json!({"candidates":[{"index":false,"finishReason":"STOP"}]}),
        json!({"candidates":[{"index":0,"finishReason":false}]}),
    ] {
        assert!(
            ResponseState::default()
                .observe(&response, None)
                .await
                .is_err(),
            "{response}"
        );
    }
}

#[tokio::test]
async fn explicit_malformed_or_unknown_content_is_never_silent_success() {
    for content in [
        json!(null),
        json!(false),
        json!(7),
        json!("opaque"),
        json!([]),
        json!({"parts":null}),
        json!({"parts":false}),
        json!({"parts":7}),
        json!({"parts":"opaque"}),
        json!({"parts":{}}),
        json!({"role":false,"parts":[{"text":"answer"}]}),
        json!({"role":null,"parts":[]}),
        json!({"role":"model","unknown_payload":{"opaque":"lost"}}),
        json!({"parts":[],"unknown_payload":{"opaque":"lost"}}),
        json!({"parts":[{"text":"answer"}],"unknown_payload":{"opaque":"lost"}}),
    ] {
        let response = json!({"candidates":[{"content":content,"finishReason":"STOP"}]});
        let mut state = ResponseState::default();
        assert!(state.observe(&response, None).await.is_err(), "{response}");
        assert!(state.finish().is_err(), "{response}");
    }
}

#[tokio::test]
async fn terminal_metadata_and_text_prefix_survive_content_validation() {
    let mut state = ResponseState::default();
    let events = state
        .observe(
            &json!({
                "modelVersion":"gemini-test-002",
                "responseId":"response-1",
                "candidates":[{
                    "content":{"role":"model","parts":[{"text":"first"}]},
                    "safetyRatings":[],
                    "citationMetadata":{"citationSources":[]},
                    "groundingMetadata":{"groundingChunks":[]}
                }]
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        events,
        vec![ModelEvent::TextStart, ModelEvent::TextDelta("first".into())]
    );
    let events = state
        .observe(
            &json!({"candidates":[{"content":{"parts":[{"text":" second"}]}}]}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(events, vec![ModelEvent::TextDelta(" second".into())]);
    assert!(state
        .observe(
            &json!({"candidates":[{"finishReason":"STOP","safetyRatings":[]}]}),
            None,
        )
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        state.finish().unwrap(),
        vec![ModelEvent::TextEnd, ModelEvent::Done(FinishReason::Stop)]
    );
}

#[tokio::test]
async fn empty_or_omitted_terminal_content_remains_valid() {
    for content in [
        None,
        Some(json!({})),
        Some(json!({"role":"model"})),
        Some(json!({"role":""})),
        Some(json!({"parts":[]})),
        Some(json!({"role":"model","parts":[]})),
    ] {
        let mut response = json!({"candidates":[{"finishReason":"STOP"}]});
        if let Some(content) = content {
            response["candidates"][0]["content"] = content;
        }
        let mut state = ResponseState::default();
        assert!(state.observe(&response, None).await.unwrap().is_empty());
        assert_eq!(
            state.finish().unwrap(),
            vec![ModelEvent::Done(FinishReason::Stop)]
        );
    }
}

#[tokio::test]
async fn corrected_candidate_overflow_clears_output_but_preserves_explicit_totals() {
    for total in [None, Some(0), Some(21)] {
        let mut state = ResponseState::default();
        let mut first =
            json!({"promptTokenCount":7,"candidatesTokenCount":2,"thoughtsTokenCount":1});
        if let Some(total) = total {
            first["totalTokenCount"] = json!(total);
        }
        state
            .observe(&json!({"usageMetadata":first}), None)
            .await
            .unwrap();
        state
            .observe(
                &json!({
                    "usageMetadata":{"candidatesTokenCount":u64::MAX},
                    "candidates":[{"finishReason":"STOP"}]
                }),
                None,
            )
            .await
            .unwrap();
        let events = state.finish().unwrap();
        let ModelEvent::Usage(usage) = events[0] else {
            panic!("usage missing");
        };
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.reasoning_tokens, Some(1));
        assert_eq!(usage.total_tokens, total);
    }
}

#[tokio::test]
async fn usage_keeps_zero_unknown_and_corrected_reports_distinct() {
    assert_eq!(gemini_usage(&json!({})), Default::default());
    let zero = gemini_usage(
        &json!({"promptTokenCount":0,"candidatesTokenCount":0,"thoughtsTokenCount":0,"totalTokenCount":0,"cachedContentTokenCount":0}),
    );
    assert_eq!(zero.input_tokens, Some(0));
    assert_eq!(zero.output_tokens, Some(0));
    assert_eq!(zero.reasoning_tokens, Some(0));
    assert_eq!(zero.cache_read_tokens, Some(0));
    let unknown = gemini_usage(&json!({"candidatesTokenCount":8,"totalTokenCount":20}));
    assert_eq!(unknown.output_tokens, None);
    assert_eq!(unknown.input_tokens, None);
    assert_eq!(unknown.reasoning_tokens, None);
    let overflow = gemini_usage(&json!({"candidatesTokenCount":u64::MAX,"thoughtsTokenCount":1}));
    assert_eq!(overflow.output_tokens, None);
    let mut state = ResponseState::default();
    state
        .observe(
            &json!({"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":4}}),
            None,
        )
        .await
        .unwrap();
    state
        .observe(
            &json!({"usageMetadata":{"thoughtsTokenCount":2,"cachedContentTokenCount":0}}),
            None,
        )
        .await
        .unwrap();
    state
        .observe(&json!({"usageMetadata":{"candidatesTokenCount":3}}), None)
        .await
        .unwrap();
    state
        .observe(&json!({"candidates":[{"finishReason":"STOP"}]}), None)
        .await
        .unwrap();
    let events = state.finish().unwrap();
    let ModelEvent::Usage(usage) = events[0] else {
        panic!("usage missing");
    };
    assert_eq!(usage.output_tokens, Some(5));
    assert_eq!(usage.total_tokens, Some(12));
    assert_eq!(usage.cache_read_tokens, Some(0));
    assert_eq!(usage.cache_write_tokens, None);
    for count in [json!(-1), json!(1.5), json!("4"), json!(null), json!(true)] {
        assert!(ResponseState::default()
            .observe(&json!({"usageMetadata":{"promptTokenCount":count}}), None)
            .await
            .is_err());
    }
}
