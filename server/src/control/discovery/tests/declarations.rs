use axum::{response::IntoResponse, Json};
use serde_json::{json, Value};

use super::{gateway, upstream, DiscoveredModel};
use crate::model::{ChannelInput, ProviderType};

const DRAFT_MARKER: &str = "fixture-discovery-reflected";

async fn discover(protocol: ProviderType, pages: Vec<Value>) -> Vec<DiscoveredModel> {
    let count = pages.len();
    let (base_url, received, task) = upstream(
        pages
            .into_iter()
            .map(|page| Json(page).into_response())
            .collect(),
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let draft = ChannelInput {
        id: None,
        name: "Declared capabilities".into(),
        protocol,
        base_url,
        use_full_url: false,
        api_key: DRAFT_MARKER.into(),
    };
    let models = desktop
        .control()
        .discover_channel_draft(draft, "")
        .await
        .unwrap();
    let (channels, _) = desktop.control().channel_catalog().await.unwrap();
    assert!(channels.is_empty());
    desktop.close().await;
    assert_eq!(received.lock().await.len(), count);
    task.abort();
    models
}

fn unknown(id: &str) -> DiscoveredModel {
    DiscoveredModel {
        id: id.into(),
        context_window_tokens: None,
        max_input_tokens: None,
        max_output_tokens: None,
        image_input: None,
    }
}

#[tokio::test]
async fn gemini_limits_are_independent_and_conflicts_survive_repeated_pages() {
    let models = discover(
        ProviderType::Gemini,
        vec![
            json!({"models":[
                {"name":"models/b","supportedGenerationMethods":["generateContent"],
                 "inputTokenLimit":65536,"outputTokenLimit":8000},
                {"name":"models/a","supportedGenerationMethods":["generateContent"],
                 "inputTokenLimit":1048576,"context_length":123,"max_tokens":8},
                {"name":"models/embedding","supportedGenerationMethods":["embedContent"],
                 "inputTokenLimit":1024}
            ],"nextPageToken":"more"}),
            json!({"models":[
                {"name":"models/a","supportedGenerationMethods":["generateContent"],
                 "outputTokenLimit":8192},
                {"name":"models/b","supportedGenerationMethods":["generateContent"],
                 "inputTokenLimit":131072,"outputTokenLimit":8000},
                {"name":"models/b","supportedGenerationMethods":["generateContent"],
                 "inputTokenLimit":65536}
            ]}),
        ],
    )
    .await;
    assert_eq!(
        models,
        [
            DiscoveredModel {
                max_input_tokens: Some(1_048_576),
                max_output_tokens: Some(8192),
                ..unknown("a")
            },
            DiscoveredModel {
                max_output_tokens: Some(8000),
                ..unknown("b")
            },
        ]
    );
}

#[tokio::test]
async fn anthropic_limits_require_positive_in_range_integers_and_never_imply_context() {
    let oversized_count = i64::from(i32::MAX) + 1;
    let models = discover(
        ProviderType::Anthropic,
        vec![
            json!({"data":[
                {"id":"a","max_input_tokens":2147483647,"max_tokens":1},
                {"id":"b","max_input_tokens":oversized_count,"max_tokens":0},
                {"id":"c","max_input_tokens":-1,"max_tokens":"8192"},
                {"id":"d","max_input_tokens":123.0,"max_tokens":true},
                {"id":"e","max_tokens":4096}
            ],"has_more":true,"last_id":"e"}),
            json!({"data":[
                {"id":"e","max_input_tokens":200000,"max_tokens":8192},
                {"id":"f","inputTokenLimit":65536,"context_length":200000,
                 "architecture":{"input_modalities":["image"]}}
            ],"has_more":false}),
        ],
    )
    .await;
    assert_eq!(
        models,
        [
            DiscoveredModel {
                max_input_tokens: Some(2_147_483_647),
                max_output_tokens: Some(1),
                ..unknown("a")
            },
            unknown("b"),
            unknown("c"),
            unknown("d"),
            DiscoveredModel {
                max_input_tokens: Some(200_000),
                ..unknown("e")
            },
            unknown("f"),
        ]
    );
}

#[tokio::test]
async fn compatible_catalogs_use_only_explicit_typed_fields_without_probes_or_raw_data() {
    for protocol in [ProviderType::OpenAiChat, ProviderType::OpenAiResponses] {
        let models = discover(
            protocol,
            vec![json!({"data":[
                "z-vision",
                {"id":DRAFT_MARKER,"context_length":1024},
                {"id":"a","context_length":128000,"description":"private description",
                 "top_provider":{"max_completion_tokens":16384},
                 "architecture":{"input_modalities":["text","image"]}},
                {"id":"b","architecture":{"input_modalities":["text","pdf"]}},
                {"id":"c","context_length":123,"architecture":{"input_modalities":["image"]}},
                {"id":"c","context_length":456,"architecture":{"input_modalities":["text"]}},
                {"id":"c","context_length":123,"architecture":{"input_modalities":["image"]}},
                {"id":"d","architecture":{"input_modalities":[]},"context_length":"65536"},
                {"id":"e","architecture":{"input_modalities":["image",false]},
                 "top_provider":{"max_completion_tokens":-1}},
                {"id":"f","architecture":{"input_modalities":"text"},
                 "pricing":{"image":"1"},"max_tokens":4096,"max_input_tokens":200000},
                {"id":"g","architecture":{"input_modalities":["unknown"]}}
            ]})],
        )
        .await;
        assert_eq!(
            models,
            [
                DiscoveredModel {
                    context_window_tokens: Some(128_000),
                    max_output_tokens: Some(16_384),
                    image_input: Some(true),
                    ..unknown("a")
                },
                DiscoveredModel {
                    image_input: Some(false),
                    ..unknown("b")
                },
                unknown("c"),
                unknown("d"),
                unknown("e"),
                unknown("f"),
                unknown("g"),
                unknown("z-vision"),
            ]
        );
    }
}

#[tokio::test]
async fn responses_discovery_supports_models_array_with_slug_and_capabilities() {
    let models = discover(
        ProviderType::OpenAiResponses,
        vec![json!({"models":[
            {"slug":"glm-5.4","display_name":"glm-5.4","context_window":1048576,"input_modalities":["text","image"]},
            {"slug":"glm-5.3","context_window":200000,"input_modalities":["text"]}
        ]})],
    )
    .await;
    assert_eq!(
        models,
        [
            DiscoveredModel {
                context_window_tokens: Some(200_000),
                image_input: Some(false),
                ..unknown("glm-5.3")
            },
            DiscoveredModel {
                context_window_tokens: Some(1_048_576),
                image_input: Some(true),
                ..unknown("glm-5.4")
            },
        ]
    );
}
