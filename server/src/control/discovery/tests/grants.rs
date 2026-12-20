use std::{sync::Arc, time::Duration};

use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use tokio::sync::Barrier;
use uuid::Uuid;

use super::{
    channel_snapshot, client, discover_saved, gated_upstream, gateway, ids, saved_draft,
    saved_source, upstream, DiscoveredModel,
};
use crate::{
    control::{
        discovery::{fetch, SavedSource},
        ControlService, ModelDiscoveryInput,
    },
    model::{ChannelInput, ChannelSummary, ModelType, ProviderType, OPENAI_CHAT_ENDPOINT},
    Error,
};

struct Channel {
    id: String,
    revision: String,
    model: String,
    draft: ModelDiscoveryInput,
    first: String,
}

#[derive(Clone, Copy)]
enum Lookup<'a> {
    Saved,
    Edited(&'a str),
    BoundModel,
}

impl Channel {
    async fn new(control: &ControlService, base: &str, model_type: ModelType) -> Self {
        let draft = ModelDiscoveryInput {
            model_type,
            ..saved_draft(base)
        };
        let first = Uuid::new_v4().to_string();
        let channel = saved_source(control, &draft, "chosen", &first).await;
        let model = channel.models[0].id.clone();
        Self {
            id: channel.id,
            revision: channel.revision,
            model,
            draft,
            first,
        }
    }

    fn input(&self) -> ChannelInput {
        ChannelInput {
            id: Some(self.id.clone()),
            name: "chosen".into(),
            protocol: self.draft.model_type.provider_type(OPENAI_CHAT_ENDPOINT),
            base_url: self.draft.base_url.clone(),
            use_full_url: false,
            api_key: String::new(),
        }
    }

    async fn discover(
        &self,
        control: &ControlService,
        lookup: Lookup<'_>,
    ) -> crate::Result<Vec<DiscoveredModel>> {
        if matches!(lookup, Lookup::BoundModel) {
            let store = &control.store;
            let binding = store
                .model_binding(&self.model)
                .await?
                .ok_or(Error::ModelRevoked)?;
            let key = store.model_api_key(&binding).await?;
            return fetch(
                &client(),
                binding.config.provider_type(),
                &self.draft.base_url,
                &key,
                &self.draft.custom_headers,
                Some(SavedSource::Model(store, &binding)),
            )
            .await;
        }
        let mut input = self.input();
        if let Lookup::Edited(key) = lookup {
            input.api_key = key.into();
        }
        control.discover_channel_draft(input, &self.revision).await
    }
}

fn first_page(model_type: ModelType) -> Response {
    match model_type {
        ModelType::OpenAi => StatusCode::NOT_FOUND.into_response(),
        ModelType::Anthropic => {
            Json(json!({"data":["first"],"has_more":true,"last_id":"next"})).into_response()
        }
        ModelType::Gemini => Json(json!({"models":[],"nextPageToken":"next"})).into_response(),
    }
}

fn last_page() -> Response {
    Json(json!({"data":["fresh"],"models":[{
        "name":"models/fresh","supportedGenerationMethods":["generateContent"]
    }]}))
    .into_response()
}

fn assert_key(headers: &HeaderMap, model_type: ModelType, key: &str) {
    match model_type {
        ModelType::OpenAi => assert!(headers["authorization"] == format!("Bearer {key}")),
        ModelType::Anthropic => assert!(headers["x-api-key"] == key),
        ModelType::Gemini => assert!(headers["x-goog-api-key"] == key),
    }
}

async fn replace_key(control: &ControlService, channel: &ChannelSummary, key: &str) {
    let input = ChannelInput {
        id: Some(channel.id.clone()),
        name: channel.name.clone(),
        protocol: channel.protocol,
        base_url: channel.base_url.clone(),
        use_full_url: channel.use_full_url,
        api_key: key.into(),
    };
    control
        .save_channel_draft(
            input,
            std::slice::from_ref(&channel.models[0].model),
            &channel.revision,
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn model_drafts_use_one_confirmed_source_for_every_page_and_alternate_endpoint() {
    for model_type in [ModelType::OpenAi, ModelType::Anthropic, ModelType::Gemini] {
        let (base, received, task) = upstream(vec![
            first_page(model_type),
            last_page(),
            first_page(model_type),
            last_page(),
        ])
        .await;
        let directory = tempfile::tempdir().unwrap();
        let desktop = gateway(&directory).await;
        let control = desktop.control();
        let saved = Uuid::new_v4().to_string();
        let edited = Uuid::new_v4().to_string();
        let mut draft = ModelDiscoveryInput {
            model_type,
            ..saved_draft(&base)
        };
        let channel = saved_source(control, &draft, "chosen", &saved).await;
        for key in ["", edited.as_str()] {
            draft.api_key = key.into();
            let result = discover_saved(control, &draft, &channel).await.unwrap();
            if model_type == ModelType::Anthropic {
                assert_eq!(result, ["first", "fresh"]);
            } else {
                assert_eq!(result, ["fresh"]);
            }
        }
        let current = channel_snapshot(control, "chosen").await;
        assert_eq!(current.revision, channel.revision);
        desktop.close().await;
        let received = received.lock().await;
        assert_eq!(received.len(), 4);
        for (pages, key) in received.as_chunks::<2>().0.iter().zip([&saved, &edited]) {
            assert_ne!(pages[0].0, pages[1].0);
            for (_, headers) in pages {
                assert_key(headers, model_type, key);
            }
        }
        task.abort();
    }
}

#[tokio::test]
async fn model_drafts_stop_before_another_page_after_key_replacement() {
    use ModelType::{Anthropic, Gemini, OpenAi};
    for (model_type, manual) in [
        (OpenAi, false),
        (OpenAi, true),
        (Anthropic, false),
        (Anthropic, true),
        (Gemini, false),
        (Gemini, true),
    ] {
        let gate = Arc::new(Barrier::new(2));
        let (base, received, task) = gated_upstream(
            vec![first_page(model_type), last_page()],
            Some(gate.clone()),
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let desktop = gateway(&directory).await;
        let control = desktop.control();
        let saved = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        let mut draft = ModelDiscoveryInput {
            model_type,
            ..saved_draft(&base)
        };
        let opened = saved_source(control, &draft, "chosen", &saved).await;
        if manual {
            draft.api_key = Uuid::new_v4().to_string();
        }
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(discover_saved(control, &draft, &opened), async {
                gate.wait().await;
                replace_key(control, &opened, &next).await;
                gate.wait().await;
            })
        })
        .await
        .expect("model discovery must release the read lock before waiting for HTTP");
        assert!(matches!(result, Err(Error::ModelRevoked)));
        let current = channel_snapshot(control, "chosen").await;
        assert_ne!(current.revision, opened.revision);
        assert!(discover_saved(control, &draft, &opened).await.is_err());
        assert_eq!(received.lock().await.len(), 1);
        let fresh = discover_saved(control, &draft, &current).await.unwrap();
        assert_eq!(fresh, ["fresh"]);
        desktop.close().await;
        let received = received.lock().await;
        assert_eq!(received.len(), 2);
        assert_key(
            &received[0].1,
            model_type,
            if manual { &draft.api_key } else { &saved },
        );
        assert_eq!(received[0].0, received[1].0);
        assert_key(
            &received[1].1,
            model_type,
            if manual { &draft.api_key } else { &next },
        );
        task.abort();
    }
}

#[tokio::test]
async fn saved_discovery_rechecks_channel_before_the_first_send() {
    let (base, received, task) = upstream(vec![]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let store = &control.store;
    let channel = Channel::new(control, &base, ModelType::OpenAi).await;
    let mut input = channel.input();
    input.validate().unwrap();
    let channel_key = store
        .channel_discovery(&input, &channel.revision)
        .await
        .unwrap()
        .unwrap();
    let edited_key = Uuid::new_v4().to_string();
    input.api_key.clone_from(&edited_key);
    assert!(store
        .channel_discovery(&input, &channel.revision)
        .await
        .unwrap()
        .is_none());
    let binding = store.model_binding(&channel.model).await.unwrap().unwrap();
    let model_key = store.model_api_key(&binding).await.unwrap();
    assert!(channel_key == channel.first);
    assert!(model_key == channel.first);
    let draft = SavedSource::Draft(store, &channel.id, &channel.revision);
    let snapshot = channel_snapshot(control, "chosen").await;
    replace_key(control, &snapshot, &Uuid::new_v4().to_string()).await;
    for (key, source) in [
        (channel_key, draft),
        (edited_key, draft),
        (model_key, SavedSource::Model(store, &binding)),
    ] {
        let result = fetch(
            &client(),
            input.protocol,
            &base,
            &key,
            &json!({}),
            Some(source),
        )
        .await;
        assert!(matches!(result, Err(Error::ModelRevoked)));
    }
    desktop.close().await;
    assert!(received.lock().await.is_empty());
    task.abort();
}

#[tokio::test]
async fn saved_discovery_stops_on_fallback_or_following_pages_after_key_replacement() {
    use Lookup::{BoundModel, Edited, Saved};
    use ModelType::{Anthropic, Gemini, OpenAi};
    let edited = Uuid::new_v4().to_string();
    for (model_type, lookup) in [
        (OpenAi, Saved),
        (OpenAi, BoundModel),
        (OpenAi, Edited(&edited)),
        (Anthropic, Saved),
        (Anthropic, BoundModel),
        (Anthropic, Edited(&edited)),
        (Gemini, Saved),
        (Gemini, BoundModel),
        (Gemini, Edited(&edited)),
    ] {
        let gate = Arc::new(Barrier::new(2));
        let (base, received, task) = gated_upstream(
            vec![first_page(model_type), last_page()],
            Some(gate.clone()),
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let desktop = gateway(&directory).await;
        let control = desktop.control();
        let mut channel = Channel::new(control, &base, model_type).await;
        let next = Uuid::new_v4().to_string();
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(channel.discover(control, lookup), async {
                gate.wait().await;
                let current = channel_snapshot(control, "chosen").await;
                replace_key(control, &current, &next).await;
                gate.wait().await;
            })
        })
        .await
        .expect("waiting for HTTP must not block key replacement");
        assert!(matches!(result, Err(Error::ModelRevoked)));
        assert_eq!(received.lock().await.len(), 1);
        if !matches!(lookup, BoundModel) {
            assert!(channel.discover(control, lookup).await.is_err());
            assert_eq!(received.lock().await.len(), 1);
            channel.revision = channel_snapshot(control, "chosen").await.revision;
        }
        let fresh = channel.discover(control, lookup).await.unwrap();
        assert_eq!(ids(&fresh), ["fresh"]);
        desktop.close().await;
        let received = received.lock().await;
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].0, received[1].0);
        let first = match lookup {
            Edited(key) => key,
            _ => &channel.first,
        };
        let second = match lookup {
            Edited(key) => key,
            _ => &next,
        };
        for ((_, headers), key) in received.iter().zip([first, second]) {
            assert_key(headers, model_type, key);
        }
        task.abort();
    }
}

#[tokio::test]
async fn new_channel_discovery_requires_an_empty_revision_and_a_fresh_key() {
    let (base, received, task) =
        upstream(vec![Json(json!({"data":["new"]})).into_response()]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let channel = Channel::new(control, &base, ModelType::OpenAi).await;
    let fresh = Uuid::new_v4().to_string();
    let create = |api_key: &str| ChannelInput {
        id: None,
        api_key: api_key.into(),
        ..channel.input()
    };
    for (key, revision) in [("", ""), (fresh.as_str(), channel.revision.as_str())] {
        assert!(control
            .discover_channel_draft(create(key), revision)
            .await
            .is_err());
    }
    assert!(received.lock().await.is_empty());
    let models = control
        .discover_channel_draft(create(&fresh), "")
        .await
        .unwrap();
    assert_eq!(ids(&models), ["new"]);
    let (channels, _) = control.channel_catalog().await.unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].id, channel.id);
    assert_eq!(channels[0].revision, channel.revision);
    desktop.close().await;
    let received = received.lock().await;
    assert_eq!(received.len(), 1);
    assert!(received[0].1["authorization"] == format!("Bearer {fresh}"));
    task.abort();
}

#[tokio::test]
async fn only_explicit_new_keys_can_discover_changed_channel_destinations() {
    let (base, original, task) = upstream(vec![]).await;
    let (other, received, other_task) =
        upstream(vec![Json(json!({"data":["new"]})).into_response()]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let channel = Channel::new(control, &base, ModelType::OpenAi).await;
    for changed in [
        ChannelInput {
            id: None,
            ..channel.input()
        },
        ChannelInput {
            id: Some(Uuid::new_v4().to_string()),
            ..channel.input()
        },
        ChannelInput {
            base_url: other.clone(),
            ..channel.input()
        },
        ChannelInput {
            base_url: format!("{base}/other"),
            ..channel.input()
        },
        ChannelInput {
            protocol: ProviderType::OpenAiResponses,
            ..channel.input()
        },
        ChannelInput {
            use_full_url: true,
            ..channel.input()
        },
    ] {
        let error = control
            .discover_channel_draft(changed, &channel.revision)
            .await
            .unwrap_err();
        let message = format!("{error} {error:?}");
        assert!(!message.contains(&channel.first));
    }
    assert!(received.lock().await.is_empty());
    let fresh = Uuid::new_v4().to_string();
    let edit = || ChannelInput {
        base_url: other.clone(),
        api_key: fresh.clone(),
        ..channel.input()
    };
    let current = channel_snapshot(control, "chosen").await;
    replace_key(control, &current, &Uuid::new_v4().to_string()).await;
    for stale in ["", channel.revision.as_str()] {
        let error = control
            .discover_channel_draft(edit(), stale)
            .await
            .unwrap_err();
        assert!(!format!("{error} {error:?}").contains(&fresh));
    }
    assert!(received.lock().await.is_empty());
    let revision = channel_snapshot(control, "chosen").await.revision;
    let models = control
        .discover_channel_draft(edit(), &revision)
        .await
        .unwrap();
    assert_eq!(ids(&models), ["new"]);
    desktop.close().await;
    assert!(original.lock().await.is_empty());
    let received = received.lock().await;
    assert_eq!(received.len(), 1);
    assert!(received[0].1["authorization"] == format!("Bearer {fresh}"));
    task.abort();
    other_task.abort();
}
