use ::image::{load_from_memory_with_format, ImageFormat};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

use super::{
    run_probe, ModelTestKind, ProviderType, OPENAI_CHAT_ENDPOINT, OPENAI_RESPONSES_ENDPOINT,
};
use crate::Error;

const QUESTION: &str = "What are the colors of the four vertical stripes in the image, from left to right? Reply with exactly four space-separated words from this list: red, green, blue, yellow, black, white. Colors may repeat. Do not add any other text.";

fn encoded_png(protocol: ProviderType, body: &Value) -> &str {
    assert!(body.get("tools").is_none());
    assert!(body.get("tool_choice").is_none());
    if protocol != ProviderType::Gemini {
        assert_eq!(body["model"], "probe-model");
        assert_eq!(body["stream"], true);
    }
    let (history, content) = match protocol {
        ProviderType::OpenAiChat => ("messages", "content"),
        ProviderType::OpenAiResponses => {
            assert_eq!(body["instructions"], "");
            ("input", "content")
        }
        ProviderType::Anthropic => {
            assert_eq!(body["system"], "");
            ("messages", "content")
        }
        ProviderType::Gemini => {
            assert!(body.get("systemInstruction").is_none());
            ("contents", "parts")
        }
    };
    let [message] = body[history].as_array().unwrap().as_slice() else {
        panic!("expected one user message");
    };
    assert_eq!(message["role"], "user");
    let [question, image] = message[content].as_array().unwrap().as_slice() else {
        panic!("expected only the question and the image");
    };
    assert_eq!(question["text"], QUESTION);
    let url = match protocol {
        ProviderType::OpenAiChat => {
            assert_eq!(question["type"], "text");
            assert_eq!(image["type"], "image_url");
            &image["image_url"]["url"]
        }
        ProviderType::OpenAiResponses => {
            assert_eq!(question["type"], "input_text");
            assert_eq!(image["type"], "input_image");
            &image["image_url"]
        }
        ProviderType::Anthropic => {
            assert_eq!(question["type"], "text");
            assert_eq!(image["type"], "image");
            assert_eq!(image["source"]["type"], "base64");
            assert_eq!(image["source"]["media_type"], "image/png");
            return image["source"]["data"].as_str().unwrap();
        }
        ProviderType::Gemini => {
            assert_eq!(image["inlineData"]["mimeType"], "image/png");
            return image["inlineData"]["data"].as_str().unwrap();
        }
    };
    url.as_str()
        .unwrap()
        .strip_prefix("data:image/png;base64,")
        .unwrap()
}

fn read_stripes(protocol: ProviderType, body: &Value) -> [&'static str; 4] {
    let bytes = STANDARD.decode(encoded_png(protocol, body)).unwrap();
    let decoded = load_from_memory_with_format(&bytes, ImageFormat::Png).unwrap();
    let pixels = decoded.as_rgb8().expect("expected an opaque RGB8 PNG");
    assert_eq!(pixels.dimensions(), (128, 128));
    let stripes: [_; 4] = std::array::from_fn(|index| pixels.get_pixel(index as u32 * 32, 0).0);
    assert!(stripes.windows(2).all(|pair| pair[0] != pair[1]));
    for (column, _, pixel) in pixels.enumerate_pixels() {
        assert!(pixel.0 == stripes[column as usize / 32]);
    }
    stripes.map(|rgb| match rgb {
        [255, 0, 0] => "red",
        [0, 255, 0] => "green",
        [0, 0, 255] => "blue",
        [255, 255, 0] => "yellow",
        [0, 0, 0] => "black",
        [255, 255, 255] => "white",
        _ => panic!("unexpected color outside the declared palette"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    Correct,
    WrongColor,
    ExtraWord,
    Truncated,
    Tool,
    StreamError,
    MissingStop,
}

fn events(protocol: ProviderType, body: &Value, reply: Reply) -> Vec<Value> {
    let mut colors = read_stripes(protocol, body);
    if reply == Reply::WrongColor {
        colors[0] = if colors[0] == "red" { "green" } else { "red" };
    }
    let mut answer = colors.join(" ");
    if reply == Reply::ExtraWord {
        answer.push_str(" PRIVATE_EXTRA");
    }
    match protocol {
        ProviderType::OpenAiChat => {
            let (first, rest) = answer.split_at(1);
            let mut last = json!({"delta":{"content":rest}, "finish_reason":"stop"});
            match reply {
                Reply::Truncated => last["finish_reason"] = json!("length"),
                Reply::Tool => {
                    last["delta"]["tool_calls"] = json!([{"index":0, "id":"unexpected", "type":"function",
                        "function":{"name":"PRIVATE_TOOL", "arguments":"{}"}}]);
                }
                Reply::MissingStop => last["finish_reason"] = Value::Null,
                _ => {}
            }
            let mut events = vec![
                json!({"choices":[{"delta":{"reasoning_content":"PRIVATE_THOUGHT"}}]}),
                json!({"choices":[{"delta":{"content":first}}]}),
                json!({"choices":[last]}),
                json!({"choices":[], "usage":{"prompt_tokens":17,"completion_tokens":5,"total_tokens":22}}),
            ];
            if reply == Reply::StreamError {
                events.push(json!({"error":{"message":"PRIVATE_UPSTREAM"}}));
            }
            events
        }
        ProviderType::OpenAiResponses => vec![json!({
            "type":"response.completed", "response":{"status":"completed", "output":[{
                "type":"message", "role":"assistant", "id":"reply",
                "content":[{"type":"output_text", "text":answer}]
            }], "usage":{"input_tokens":17,"output_tokens":5,"total_tokens":22}}
        })],
        ProviderType::Anthropic => vec![
            json!({"type":"message_start", "message":{"usage":{"input_tokens":17,"output_tokens":0}}}),
            json!({"type":"content_block_start", "index":0, "content_block":{"type":"text", "text":""}}),
            json!({"type":"content_block_delta", "index":0, "delta":{"type":"text_delta", "text":answer}}),
            json!({"type":"content_block_stop", "index":0}),
            json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ],
        ProviderType::Gemini => vec![json!({
            "candidates":[{"content":{"role":"model", "parts":[{
                "text":colors.join(" \n\t").to_ascii_uppercase()
            }]}, "finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":17,"candidatesTokenCount":5,
                "thoughtsTokenCount":0,"totalTokenCount":22}
        })],
    }
}

fn assert_redacted(message: &str) {
    assert!(!message.contains("PRIVATE_"));
    assert!(!message.contains("iVBOR") && !message.contains("image/png"));
    let palette = ["red", "green", "blue", "yellow", "black", "white"];
    let lower = message.to_ascii_lowercase();
    let mut words = lower.split(|ch: char| !ch.is_ascii_alphabetic());
    assert!(!words.any(|word| palette.contains(&word)));
}

async fn check_image(protocol: ProviderType, reply: Reply) {
    let endpoint = match protocol {
        ProviderType::OpenAiChat => OPENAI_CHAT_ENDPOINT,
        ProviderType::OpenAiResponses => OPENAI_RESPONSES_ENDPOINT,
        ProviderType::Anthropic => "/v1/messages",
        ProviderType::Gemini => "/v1beta/models/probe-model:streamGenerateContent",
    };
    let (receipt, call) = run_probe(protocol, endpoint, ModelTestKind::Image, move |body| {
        events(protocol, body, reply)
    })
    .await;
    assert!(receipt.call_id.starts_with("model-test-image-"));
    assert_eq!(call.tool_count, 0);
    assert!(call.first_valid_response_at_ms.is_some());
    assert!(call.first_text_at_ms.is_some());
    if reply == Reply::Correct {
        let result = receipt.result.unwrap();
        assert!(result.output.is_empty());
        assert!(!result.tokens_estimated);
        assert_eq!(result.output_tokens, 5);
        assert!(result.first_valid_response_ms.is_some());
        assert_eq!(call.status, "completed");
        assert_eq!(call.finish_reason.as_deref(), Some("stop"));
        assert!(call.error_message.is_none() && call.error_kind.is_none());
    } else {
        let Err(Error::Provider(message)) = receipt.result else {
            panic!("accepted an invalid image reply: {reply:?}");
        };
        assert_redacted(&message);
        assert_eq!(call.status, "error");
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert_redacted(call.error_message.as_deref().unwrap_or_default());
        if reply == Reply::StreamError {
            assert!(call.finish_reason.is_none());
            assert!(!serde_json::to_string(&call).unwrap().contains("PRIVATE_"));
        }
    }
}

#[tokio::test]
async fn image_probe_reads_the_sent_png_with_no_agent_or_detailed_payloads() {
    for protocol in [
        ProviderType::OpenAiChat,
        ProviderType::OpenAiResponses,
        ProviderType::Anthropic,
        ProviderType::Gemini,
    ] {
        check_image(protocol, Reply::Correct).await;
    }
}

#[tokio::test]
async fn invalid_image_replies_fail_without_retries_or_losing_reported_usage() {
    for reply in [
        Reply::WrongColor,
        Reply::ExtraWord,
        Reply::Truncated,
        Reply::Tool,
        Reply::StreamError,
    ] {
        check_image(ProviderType::OpenAiChat, reply).await;
    }
}

#[tokio::test]
async fn chat_done_without_an_explicit_stop_cannot_verify_an_image() {
    check_image(ProviderType::OpenAiChat, Reply::MissingStop).await;
}
