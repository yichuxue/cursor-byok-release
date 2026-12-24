use super::*;

fn descriptor() -> CatalogModel {
    CatalogModel {
        id: "custom:test/model".into(),
        model_id: "model".into(),
        display_name: "Plugin Model".into(),
        description: None,
        provider_type: "test".into(),
        max_output_tokens: None,
        images: false,
        context_window: None,
        efforts: None,
        default_context: None,
        default_effort: None,
        fast: true,
        default_fast: false,
    }
}

#[test]
fn cli_plugin_model_details_use_local_routing_credentials() {
    let details = usable_plugin_model(&descriptor());
    assert_eq!(details.model_id, "custom:test/model");
    let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
        details.credentials.expect("API credentials")
    else {
        panic!("expected API key credentials");
    };
    assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
    assert_eq!(credentials.base_url, None);
}

#[test]
fn plugin_model_publishes_persistent_channel_badge_in_picker() {
    let mut model = descriptor();
    model.provider_type = "  小文中转站  ".into();
    let available = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(
        available.model_picker_badges,
        vec![ModelPickerBadge {
            label: "小文中转站".into(),
            variant: BADGE_VARIANT_ACCENT,
            dismiss_on_selection: false,
        }]
    );

    let json = serde_json::to_value(&available).unwrap();
    assert_eq!(
        json["modelPickerBadges"],
        serde_json::json!([{
            "label": "小文中转站",
            "variant": BADGE_VARIANT_ACCENT,
            "dismissOnSelection": false,
        }])
    );

    model.provider_type = "   ".into();
    let fallback = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(
        fallback.model_picker_badges,
        vec![ModelPickerBadge {
            label: FALLBACK_BYOK_BADGE_LABEL.into(),
            variant: BADGE_VARIANT_ACCENT,
            dismiss_on_selection: false,
        }]
    );
}

#[test]
fn every_preset_is_offered_whatever_the_default_is() {
    let model = available_plugin_model(&descriptor(), ContextPreset::M1, SmartModeClassifier::Off);
    let context = model
        .parameter_definitions
        .iter()
        .find(|parameter| parameter.id == "context")
        .expect("context parameter");
    let values: Vec<&str> = context
        .parameter_type
        .as_ref()
        .and_then(|parameter_type| parameter_type.enum_parameter.as_ref())
        .expect("context enum")
        .values
        .iter()
        .map(|value| value.value.as_str())
        .collect();
    assert_eq!(values, ["200k", "356k", "500k", "800k", "1m"]);
    assert_eq!(
        model.variants.len(),
        ContextPreset::ALL.len() * (BASE_EFFORTS.len() + NAMED_EFFORTS.len()) * FastMode::ALL.len()
    );
}

fn parameter_values(model: &AvailableModel, parameter: &str) -> Vec<String> {
    let Some(parameter_type) = model
        .parameter_definitions
        .iter()
        .find(|definition| definition.id == parameter)
        .and_then(|definition| definition.parameter_type.as_ref())
    else {
        return Vec::new();
    };
    if let Some(enum_parameter) = parameter_type.enum_parameter.as_ref() {
        return enum_parameter
            .values
            .iter()
            .map(|value| value.value.clone())
            .collect();
    }
    parameter_type
        .boolean_parameter
        .as_ref()
        .map(|boolean| {
            boolean
                .values
                .iter()
                .map(|value| value.value.clone())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn model_limits_narrow_context_efforts_and_fast_variants() {
    let mut model = descriptor();
    model.context_window = Some(356_000);
    model.efforts = Some(vec!["low".into(), "high".into()]);
    model.fast = false;
    let available = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(parameter_values(&available, "context"), ["200k", "356k"]);
    assert_eq!(
        parameter_values(&available, "reasoning"),
        ["default", "none", "low", "high"]
    );
    assert_eq!(
        parameter_labels(&available, "reasoning"),
        ["Default", "Off", "Low", "High"]
    );
    assert_eq!(parameter_values(&available, "fast"), ["false"]);
    assert_eq!(available.variants.len(), 2 * 4);
    assert!(
        available
            .variants
            .iter()
            .all(|variant| !variant.display_name.contains("Fast"))
    );

    let unlimited =
        available_plugin_model(&descriptor(), ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(unlimited.variants.len(), ContextPreset::ALL.len() * 7 * 2);
}

fn parameter_labels(model: &AvailableModel, parameter: &str) -> Vec<String> {
    model
        .parameter_definitions
        .iter()
        .find(|definition| definition.id == parameter)
        .and_then(|definition| definition.parameter_type.as_ref())
        .and_then(|parameter_type| parameter_type.enum_parameter.as_ref())
        .map(|enum_parameter| {
            enum_parameter
                .values
                .iter()
                .filter_map(|value| value.display_name.clone())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_window_that_is_no_preset_is_offered_as_its_own_custom_choice() {
    let mut model = descriptor();
    model.context_window = Some(922_000);
    let available = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(
        parameter_values(&available, "context"),
        ["200k", "356k", "500k", "800k", "922000"]
    );
    assert_eq!(
        parameter_labels(&available, "context"),
        ["200K", "356K", "500K", "800K", "922K (Custom)"]
    );
    let custom = available
        .variants
        .iter()
        .find(|variant| {
            variant
                .parameter_values
                .iter()
                .any(|value| value.id == "context" && value.value == "922000")
                && variant.display_name.contains("High")
                && !variant.display_name.contains("Fast")
        })
        .expect("the custom window keeps its own variants");
    assert!(custom.display_name.contains("922K (Custom)"), "{custom:?}");
    assert_eq!(
        available.variants.len(),
        5 * (BASE_EFFORTS.len() + NAMED_EFFORTS.len()) * FastMode::ALL.len()
    );
}

#[test]
fn a_window_below_every_preset_is_offered_alone() {
    let mut model = descriptor();
    model.context_window = Some(100_000);
    let available = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(parameter_values(&available, "context"), ["100000"]);
    assert_eq!(parameter_labels(&available, "context"), ["100K (Custom)"]);
}

#[test]
fn a_window_that_is_a_preset_is_not_offered_twice() {
    let mut model = descriptor();
    model.context_window = Some(800_000);
    let available = available_plugin_model(&model, ContextPreset::K800, SmartModeClassifier::Off);
    assert_eq!(
        parameter_values(&available, "context"),
        ["200k", "356k", "500k", "800k"]
    );
    assert_eq!(
        parameter_labels(&available, "context"),
        ["200K", "356K", "500K", "800K"]
    );
}

#[test]
fn the_chosen_preset_is_the_preselected_variant_and_loses_its_suffix() {
    let model =
        available_plugin_model(&descriptor(), ContextPreset::K500, SmartModeClassifier::Off);
    let default_variants: Vec<&ModelVariant> = model
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(default_variants.len(), 1, "exactly one variant is default");
    let preselected = default_variants[0];
    assert!(
        preselected
            .parameter_values
            .iter()
            .any(|value| value.id == "context" && value.value == "500k"),
        "the default variant carries the chosen preset"
    );
    assert!(
        preselected
            .parameter_values
            .iter()
            .any(|value| value.id == "reasoning" && value.value == "default"),
        "the default variant uses default reasoning"
    );
    assert_eq!(
        preselected.display_name, "Plugin Model",
        "the default variant carries the bare model name without suffix"
    );
    let other = model
        .variants
        .iter()
        .find(|variant| {
            variant
                .parameter_values
                .iter()
                .any(|value| value.id == "context" && value.value == "200k")
                && variant
                    .parameter_values
                    .iter()
                    .any(|value| value.id == "reasoning" && value.value == "default")
                && !variant.display_name.contains("Fast")
        })
        .expect("the other presets keep their label");
    assert!(other.display_name.contains("200K"), "{other:?}");
    assert_eq!(other.is_default_non_max_config, None);
}

#[test]
fn a_saved_preset_reads_back_and_survives_a_broken_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    assert_eq!(settings.default_context(), ContextPreset::K200);

    settings.set_default_context(ContextPreset::M1).unwrap();
    assert_eq!(
        CatalogSettings::at(path.clone()).default_context(),
        ContextPreset::M1
    );
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"defaultContext\": \"1m\""), "{raw}");

    std::fs::write(&path, "{ not json").unwrap();
    assert_eq!(
        CatalogSettings::at(path).default_context(),
        ContextPreset::K200,
        "a corrupt file falls back instead of failing the picker"
    );
}

#[test]
fn available_models_includes_enabled_custom_provider_models() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "acme",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("main"),
            Some("sk-custom-12345678"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: None,
                images: true,
                max_output_tokens: None,
                ..Default::default()
            }],
        )
        .unwrap();

    let combined = providers.configured_models();
    assert!(combined.iter().any(
        |model| model.id == format!("custom:{pid}/gpt-5") && model.display_name == "GPT-5"
    ));
}

#[test]
fn catalog_revision_is_stable_when_unchanged_and_changes_on_model_or_picker_edits() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let settings = CatalogSettings::at(dir.path().join("catalog.json"));

    let rev_empty_a = catalog_revision(&providers, &settings);
    let rev_empty_b = catalog_revision(&providers, &settings);
    assert_eq!(rev_empty_a.len(), 16);
    assert_eq!(rev_empty_a, rev_empty_b);

    let (pid, _) = providers
        .create_provider(
            "小文中转站",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("main"),
            Some("sk-custom-12345678"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: None,
                images: true,
                max_output_tokens: None,
                ..Default::default()
            }],
        )
        .unwrap();
    let rev_added = catalog_revision(&providers, &settings);
    assert_ne!(rev_added, rev_empty_a);
    assert_eq!(rev_added, catalog_revision(&providers, &settings));

    settings.set_default_context(ContextPreset::M1).unwrap();
    let rev_ctx = catalog_revision(&providers, &settings);
    assert_ne!(rev_ctx, rev_added);
}

#[test]
fn renaming_model_or_channel_keeps_stable_model_id_and_updates_display_and_revision() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let settings = CatalogSettings::at(dir.path().join("catalog.json"));
    let (pid, _) = providers
        .create_provider(
            "Primary Relay",
            "https://relay.example/v1",
            crate::providers::ProtocolKind::Anthropic,
            Some("main"),
            Some("sk-custom-12345678"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "claude-opus-4-6".into(),
                display_name: "Claude Opus".into(),
                images: true,
                max_output_tokens: Some(16_384),
                context_window: Some(200_000),
                ..Default::default()
            }],
        )
        .unwrap();

    let stable_id = format!("custom:{pid}/claude-opus-4-6");
    let before_rev = catalog_revision(&providers, &settings);
    let before =
        build_available_models_addition(&providers, &settings, &providers.configured_models());
    let before_variant_ids: Vec<_> = before.models[0]
        .variants
        .iter()
        .map(|variant| variant.variant_string_representation.clone())
        .collect();
    let before_legacy_slugs = before.models[0].legacy_slugs.clone();

    providers
        .update_models(
            &pid,
            vec![crate::providers::ModelUpdate {
                model_id: "claude-opus-4-6".into(),
                display_name: "  My\nAlias\tOpus  ".into(),
                protocol: None,
                images: true,
                max_output_tokens: Some(16_384),
                context_window: Some(200_000),
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: true,
                default_fast: false,
                call_id_policy: crate::providers::CallIdPolicy::default(),
                system_prompt: None,
                headers: Vec::new(),
                extra_params: None,
            }],
        )
        .unwrap();
    providers
        .update_provider(
            &pid,
            "Renamed Relay",
            "https://relay.example/v1",
            crate::providers::ProtocolKind::Anthropic,
        )
        .unwrap();

    let after_rev = catalog_revision(&providers, &settings);
    let after =
        build_available_models_addition(&providers, &settings, &providers.configured_models());
    let after_entry = &after.models[0];
    let after_variant_ids: Vec<_> = after_entry
        .variants
        .iter()
        .map(|variant| variant.variant_string_representation.clone())
        .collect();

    assert_ne!(after_rev, before_rev);
    assert_eq!(after_entry.name, stable_id);
    assert_eq!(
        after_entry.server_model_name.as_deref(),
        Some(stable_id.as_str())
    );
    assert_eq!(after.model_names, vec![stable_id.clone()]);
    assert_eq!(after_variant_ids, before_variant_ids);
    assert_eq!(after_entry.legacy_slugs, before_legacy_slugs);
    assert_eq!(
        after_entry.client_display_name.as_deref(),
        Some("My Alias Opus")
    );
    assert_eq!(
        after_entry.inputbox_short_model_name.as_deref(),
        Some("My Alias Opus")
    );
    assert_eq!(after_entry.vendor_name.as_deref(), Some("Renamed Relay"));
    assert_eq!(after_entry.model_picker_badges[0].label, "Renamed Relay");
    assert_eq!(
        providers.model(&stable_id).unwrap().display_name,
        "My Alias Opus"
    );
}

#[test]
fn auto_review_model_persists_normalizes_and_broadcasts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    let rx = settings.subscribe_auto_review();
    assert_eq!(settings.auto_review_model(), None);
    assert_eq!(*rx.borrow(), None);

    settings
        .set_auto_review_model(Some("  custom:acme/gpt-4o-mini  ".into()))
        .unwrap();
    assert_eq!(
        settings.auto_review_model().as_deref(),
        Some("custom:acme/gpt-4o-mini")
    );
    assert_eq!(rx.borrow().as_deref(), Some("custom:acme/gpt-4o-mini"));
    assert_eq!(
        CatalogSettings::at(path).auto_review_model().as_deref(),
        Some("custom:acme/gpt-4o-mini")
    );

    settings.set_auto_review_model(Some("   ".into())).unwrap();
    assert_eq!(settings.auto_review_model(), None);
    assert_eq!(*rx.borrow(), None);
}

#[test]
fn commit_message_model_persists_and_normalizes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    assert_eq!(settings.commit_message_model(), None);

    settings
        .set_commit_message_model(Some("  custom:acme/gpt-4o-mini  ".into()))
        .unwrap();
    assert_eq!(
        settings.commit_message_model().as_deref(),
        Some("custom:acme/gpt-4o-mini")
    );
    assert_eq!(
        CatalogSettings::at(path).commit_message_model().as_deref(),
        Some("custom:acme/gpt-4o-mini")
    );

    settings
        .set_commit_message_model(Some("   ".into()))
        .unwrap();
    assert_eq!(settings.commit_message_model(), None);
}

#[test]
fn reasoning_effort_settings_persist_normalize_and_reject_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    assert_eq!(settings.auto_review_reasoning_effort(), None);
    assert_eq!(settings.commit_message_reasoning_effort(), None);

    settings
        .set_auto_review_reasoning_effort(Some("  LOW  ".into()))
        .unwrap();
    settings
        .set_commit_message_reasoning_effort(Some("xhigh".into()))
        .unwrap();
    assert_eq!(
        settings.auto_review_reasoning_effort().as_deref(),
        Some("low")
    );
    assert_eq!(
        settings.commit_message_reasoning_effort().as_deref(),
        Some("xhigh")
    );

    let reloaded = CatalogSettings::at(path);
    assert_eq!(
        reloaded.auto_review_reasoning_effort().as_deref(),
        Some("low")
    );
    assert_eq!(
        reloaded.commit_message_reasoning_effort().as_deref(),
        Some("xhigh")
    );

    settings
        .set_auto_review_reasoning_effort(Some("bogus".into()))
        .unwrap();
    settings
        .set_commit_message_reasoning_effort(Some("   ".into()))
        .unwrap();
    assert_eq!(settings.auto_review_reasoning_effort(), None);
    assert_eq!(settings.commit_message_reasoning_effort(), None);
}

#[test]
fn ask_question_settings_default_normalize_persist_and_broadcast() {
    use crate::loop_service::{AskQuestionGuidance, AskQuestionMode};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    let rx = settings.subscribe_ask_question();
    assert_eq!(settings.ask_question(), AskQuestionSettings::default());
    assert_eq!(*rx.borrow(), AskQuestionSettings::default());

    let updated = AskQuestionSettings {
        enabled_modes: vec![
            AskQuestionMode::Multitask,
            AskQuestionMode::Plan,
            AskQuestionMode::Multitask,
        ],
        anti_tool_description: false,
        guidance: AskQuestionGuidance::Full,
        anti_user_rule: true,
        anti_system_reminder: true,
        auto_reject_first: true,
    };
    settings.set_ask_question(updated).unwrap();

    let expected = AskQuestionSettings {
        enabled_modes: vec![AskQuestionMode::Plan, AskQuestionMode::Multitask],
        anti_tool_description: false,
        guidance: AskQuestionGuidance::Full,
        anti_user_rule: true,
        anti_system_reminder: true,
        auto_reject_first: true,
    };
    assert_eq!(settings.ask_question(), expected);
    assert_eq!(*rx.borrow(), expected);
    assert_eq!(CatalogSettings::at(path).ask_question(), expected);
}

#[test]
fn subagent_mode_defaults_persists_and_broadcasts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    let rx = settings.subscribe_subagent_mode();
    assert_eq!(settings.subagent_mode(), SubagentMode::Sync);
    assert_eq!(*rx.borrow(), SubagentMode::Sync);

    settings.set_subagent_mode(SubagentMode::Async).unwrap();
    assert_eq!(settings.subagent_mode(), SubagentMode::Async);
    assert_eq!(*rx.borrow(), SubagentMode::Async);
    assert_eq!(
        CatalogSettings::at(path).subagent_mode(),
        SubagentMode::Async
    );
}

#[test]
fn hide_official_models_defaults_off_and_persists() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());
    assert!(!settings.hide_official_models());

    settings
        .set_official_models(OfficialModels::Hidden)
        .unwrap();
    assert!(settings.hide_official_models());
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"hideOfficialModels\": true"), "{raw}");
    assert!(CatalogSettings::at(path.clone()).hide_official_models());

    settings.set_official_models(OfficialModels::Shown).unwrap();
    assert!(!settings.hide_official_models());
    assert!(!CatalogSettings::at(path).hide_official_models());
}

#[test]
fn available_model_advertises_smart_mode_classifier_only_when_supported() {
    let off = available_plugin_model(&descriptor(), ContextPreset::K200, SmartModeClassifier::Off);
    assert_eq!(off.supports_smart_mode_classifier, None);

    let supported = available_plugin_model(
        &descriptor(),
        ContextPreset::K200,
        SmartModeClassifier::Supported,
    );
    assert_eq!(supported.supports_smart_mode_classifier, Some(true));
}

#[tokio::test]
async fn system_one_auto_review_model_enables_classifier_without_entering_catalog() {
    use axum::{Router, body::to_bytes, routing::post};
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "openrouter",
            "https://openrouter.ai/api/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-12345678"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![
                crate::providers::AddModelInput {
                    id: "gpt-5".into(),
                    display_name: "GPT-5".into(),
                    ..Default::default()
                },
                crate::providers::AddModelInput {
                    id: "perplexity/pplx-decider-flash-v1.3:free".into(),
                    display_name: "Decider Flash".into(),
                    protocol: Some(crate::providers::ProtocolKind::SystemOne),
                    ..Default::default()
                },
            ],
        )
        .unwrap();
    let chat_id = format!("custom:{pid}/gpt-5");
    let decider_id = format!("custom:{pid}/perplexity/pplx-decider-flash-v1.3:free");

    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    settings.set_auto_review_model(Some(decider_id)).unwrap();

    let app = Router::new()
        .route("/catalog", post(available_models))
        .layer(Extension(providers))
        .layer(Extension(CursorProxy::default()))
        .layer(Extension(settings))
        .layer(Extension(OfficialCatalog::new()));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/catalog")
                .header(
                    header::AUTHORIZATION,
                    crate::backend::local_cursor_authorization_for_test(),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = AvailableModelsAddition::decode(bytes).unwrap();
    assert_eq!(decoded.model_names, vec![chat_id.clone()]);
    assert_eq!(decoded.models.len(), 1);
    assert_eq!(decoded.models[0].name, chat_id);
    assert_eq!(decoded.models[0].supports_smart_mode_classifier, Some(true));
    assert!(!decoded.use_model_parameters);
    assert!(decoded.display_configuration.is_none());
}

fn store_with_custom_chat_model() -> (tempfile::TempDir, ProviderStore, String) {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "acme",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("main"),
            Some("sk-custom-12345678"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                ..Default::default()
            }],
        )
        .unwrap();
    (dir, providers, format!("custom:{pid}/gpt-5"))
}

struct OfficialUpstream {
    url: String,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for OfficialUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn official_upstream(body: Vec<u8>) -> OfficialUpstream {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;

    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let payload = Arc::new(body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let app = Router::new().fallback(move || {
            let counted = Arc::clone(&counted);
            let payload = Arc::clone(&payload);
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                crate::backend::proto_bytes_response((*payload).clone())
            }
        });
        let _ = axum::serve(listener, app).await;
    });
    OfficialUpstream {
        url: format!("http://{addr}"),
        hits,
        task,
    }
}

fn official_available_body() -> Vec<u8> {
    AvailableModelsAddition {
        model_names: vec!["claude-4.5-opus".into()],
        models: vec![AvailableModel {
            name: "claude-4.5-opus".into(),
            default_on: true,
            ..Default::default()
        }],
        ..Default::default()
    }
    .encode_to_vec()
}

fn official_usable_body() -> Vec<u8> {
    UsableModelsAddition {
        models: vec![agent::ModelDetails {
            model_id: "claude-4.5-opus".into(),
            display_name: "Claude 4.5 Opus".into(),
            ..Default::default()
        }],
    }
    .encode_to_vec()
}

#[derive(Clone, Copy)]
enum CatalogRpc {
    Available,
    Usable,
}

async fn post_catalog_rpc(
    providers: ProviderStore,
    settings: Arc<CatalogSettings>,
    proxy: CursorProxy,
    path: &str,
    rpc: CatalogRpc,
) -> Vec<u8> {
    use axum::{Router, body::to_bytes, routing::post};
    use tower::ServiceExt;

    let app = match rpc {
        CatalogRpc::Available => Router::new().route(path, post(available_models)),
        CatalogRpc::Usable => Router::new().route(path, post(usable_models)),
    }
    .layer(Extension(providers))
    .layer(Extension(proxy))
    .layer(Extension(settings))
    .layer(Extension(OfficialCatalog::new()));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn available_models_merges_official_models_by_default() {
    use std::sync::atomic::Ordering;

    let (dir, providers, local_id) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let upstream = official_upstream(official_available_body()).await;
    let bytes = post_catalog_rpc(
        providers,
        settings,
        CursorProxy::at(&upstream.url),
        "/catalog",
        CatalogRpc::Available,
    )
    .await;
    let decoded = AvailableModelsAddition::decode(bytes.as_slice()).unwrap();
    assert!(
        decoded.model_names.contains(&"claude-4.5-opus".into()),
        "{decoded:?}"
    );
    assert!(decoded.model_names.contains(&local_id), "{decoded:?}");
    assert!(!decoded.use_model_parameters);
    assert!(decoded.display_configuration.is_none());
    assert!(upstream.hits.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn available_models_omits_official_models_when_hidden() {
    use std::sync::atomic::Ordering;

    let (dir, providers, local_id) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    settings
        .set_official_models(OfficialModels::Hidden)
        .unwrap();
    let upstream = official_upstream(official_available_body()).await;
    let bytes = post_catalog_rpc(
        providers,
        settings,
        CursorProxy::at(&upstream.url),
        "/catalog",
        CatalogRpc::Available,
    )
    .await;
    let decoded = AvailableModelsAddition::decode(bytes.as_slice()).unwrap();
    assert_eq!(decoded.model_names, vec![local_id.clone()]);
    assert_eq!(decoded.models.len(), 1);
    assert_eq!(decoded.models[0].name, local_id);
    assert!(decoded.use_model_parameters);
    assert_eq!(
        decoded
            .display_configuration
            .and_then(|config| config.routed_model_view_config)
            .and_then(|config| config.hide_routed_model_view),
        Some(true)
    );
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn usable_models_omits_official_models_when_hidden() {
    use std::sync::atomic::Ordering;

    let (dir, providers, local_id) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    settings
        .set_official_models(OfficialModels::Hidden)
        .unwrap();
    let upstream = official_upstream(official_usable_body()).await;
    let bytes = post_catalog_rpc(
        providers,
        settings,
        CursorProxy::at(&upstream.url),
        "/usable",
        CatalogRpc::Usable,
    )
    .await;
    let decoded = UsableModelsAddition::decode(bytes.as_slice()).unwrap();
    assert_eq!(decoded.models.len(), 1);
    assert_eq!(decoded.models[0].model_id, local_id);
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
}

#[test]
fn default_variant_always_defaults_to_default_effort_even_when_high_is_excluded() {
    let mut model = descriptor();
    model.efforts = Some(vec!["low".into(), "medium".into()]);
    let available = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    let defaults: Vec<&ModelVariant> = available
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(defaults.len(), 1);
    assert!(
        defaults[0]
            .parameter_values
            .iter()
            .any(|value| value.id == "reasoning" && value.value == "default")
    );
    assert_eq!(defaults[0].display_name, "Plugin Model");
}

#[test]
fn model_with_window_smaller_than_default_context_still_has_one_default_variant() {
    // 128K model under 200K global default: only custom 128000 is offered, and it must be default.
    let mut small_custom = descriptor();
    small_custom.context_window = Some(128_000);
    let available =
        available_plugin_model(&small_custom, ContextPreset::K200, SmartModeClassifier::Off);
    let defaults: Vec<&ModelVariant> = available
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(
        defaults.len(),
        1,
        "128k model must have exactly one default"
    );
    assert!(
        defaults[0]
            .parameter_values
            .iter()
            .any(|value| value.id == "context" && value.value == "128000")
    );
    assert_eq!(defaults[0].display_name, "Plugin Model");

    // 356K model under 500K global default: picks largest fitting preset (356k).
    let mut smaller_preset = descriptor();
    smaller_preset.context_window = Some(356_000);
    let available = available_plugin_model(
        &smaller_preset,
        ContextPreset::K500,
        SmartModeClassifier::Off,
    );
    let defaults: Vec<&ModelVariant> = available
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(
        defaults.len(),
        1,
        "356k model under 500k default must have one default"
    );
    assert!(
        defaults[0]
            .parameter_values
            .iter()
            .any(|value| value.id == "context" && value.value == "356k")
    );
    assert_eq!(defaults[0].display_name, "Plugin Model");
}

#[test]
fn available_models_json_uses_proto3_camel_case_and_merges_upstream() {
    let model = descriptor();
    let addition = available_models_addition(
        &[model],
        ContextPreset::K200,
        SmartModeClassifier::Off,
        OfficialModels::Shown,
    );
    let upstream = serde_json::json!({
        "modelNames": ["official-model"],
        "models": [{ "name": "official-model", "defaultOn": true }]
    });
    let merged_bytes =
        merge_json_catalog(&serde_json::to_vec(&upstream).unwrap(), &addition).unwrap();
    let merged: serde_json::Value = serde_json::from_slice(&merged_bytes).unwrap();
    let names = merged["modelNames"].as_array().unwrap();
    assert_eq!(names[0], "official-model");
    assert!(names.len() > 1);
    let models = merged["models"].as_array().unwrap();
    assert_eq!(models.len(), 2);
    assert!(models[1].get("clientDisplayName").is_some());
    assert!(models[1].get("parameterDefinitions").is_some());
}

async fn spawn_mode_catalog_upstream(
    mode: Arc<std::sync::atomic::AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::io::Write;
    use std::sync::atomic::Ordering;

    use axum::Router;
    use flate2::{Compression, write::GzEncoder};

    use crate::loop_service::connect_frames::{COMPRESSION_FLAG, encode_connect_frame};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let app = Router::new().fallback(move || {
            let current = mode.load(Ordering::SeqCst);
            async move {
                match current {
                    0 => {
                        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                        encoder.write_all(&official_available_body()).unwrap();
                        let gz = encoder.finish().unwrap();
                        let framed = encode_connect_frame(COMPRESSION_FLAG, &gz).unwrap();
                        let mut response = Response::new(Body::from(framed));
                        response.headers_mut().insert(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/connect+proto"),
                        );
                        response
                            .headers_mut()
                            .insert("connect-content-encoding", HeaderValue::from_static("gzip"));
                        response
                    }
                    1 => {
                        let mut response = Response::new(Body::from("upstream outage"));
                        *response.status_mut() = StatusCode::BAD_GATEWAY;
                        response
                    }
                    2 => {
                        let mut response = Response::new(Body::from("revoked"));
                        *response.status_mut() = StatusCode::UNAUTHORIZED;
                        response
                    }
                    _ => {
                        let mut response = Response::new(Body::from("bad request"));
                        *response.status_mut() = StatusCode::BAD_REQUEST;
                        response
                    }
                }
            }
        });
        let _ = axum::serve(listener, app).await;
    });
    (upstream_url, server)
}

#[tokio::test]
async fn available_models_caches_gzip_upstream_evicts_on_401_and_fails_closed_without_cache() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{Router, body::to_bytes, routing::post};
    use tower::ServiceExt;

    let (dir, providers, local_id) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let official_catalog =
        OfficialCatalog::with_cache_path(Some(dir.path().join("cursor-available-models.pb")));

    let mode = Arc::new(AtomicUsize::new(0));
    let (upstream_url, server) = spawn_mode_catalog_upstream(Arc::clone(&mode)).await;

    let app = Router::new()
        .route("/catalog", post(available_models))
        .layer(Extension(providers))
        .layer(Extension(CursorProxy::at(&upstream_url)))
        .layer(Extension(settings))
        .layer(Extension(official_catalog));

    let auth = "Bearer real-token-cache-test";
    let call = |app: Router| async move {
        app.oneshot(
            Request::post("/catalog")
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
    };

    // 1. Live gzip-framed 200 caches official models and merges BYOK.
    let response = call(app.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get("connect-content-encoding").is_none());
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let (_, payload) = unwrap_unary_payload(&body, 1024 * 1024).unwrap();
    let decoded = AvailableModelsAddition::decode(payload.as_ref()).unwrap();
    assert!(decoded.model_names.contains(&"claude-4.5-opus".into()));
    assert!(decoded.model_names.contains(&local_id));

    // 2. Transient 502 serves cached official models + live BYOK models.
    mode.store(1, Ordering::SeqCst);
    let response = call(app.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = AvailableModelsAddition::decode(body.as_ref()).unwrap();
    assert!(decoded.model_names.contains(&"claude-4.5-opus".into()));
    assert!(decoded.model_names.contains(&local_id));

    // 3. Non-transient 400 passes through verbatim without evicting cache.
    mode.store(3, Ordering::SeqCst);
    assert_eq!(call(app.clone()).await.status(), StatusCode::BAD_REQUEST);

    // 4. 401 evicts cache and passes 401 through for real auth.
    mode.store(2, Ordering::SeqCst);
    assert_eq!(call(app.clone()).await.status(), StatusCode::UNAUTHORIZED);

    // 5. After eviction, transient 502 fails closed on real auth.
    mode.store(1, Ordering::SeqCst);
    assert!(!call(app).await.status().is_success());

    server.abort();
}

#[tokio::test]
async fn default_model_handlers_forward_upstream_when_local_models_empty() {
    use axum::{Router, body::to_bytes, routing::post};
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let upstream = official_upstream(
        DefaultModelResponse {
            model: "official-default".into(),
            thinking_model: "official-thinking".into(),
            max_mode: false,
            next_default_set_date: String::new(),
        }
        .encode_to_vec(),
    )
    .await;

    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let app = Router::new()
        .route("/default", post(default_model))
        .layer(Extension(providers))
        .layer(Extension(settings))
        .layer(Extension(CursorProxy::at(&upstream.url)));

    let response = app
        .clone()
        .oneshot(
            Request::post("/default")
                .header(header::AUTHORIZATION, "Bearer real-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = DefaultModelResponse::decode(body.as_ref()).unwrap();
    assert_eq!(decoded.model, "official-default");

    // Local-only cursor token does NOT forward upstream even when empty.
    let response = app
        .oneshot(
            Request::post("/default")
                .header(
                    header::AUTHORIZATION,
                    crate::backend::local_cursor_authorization_for_test(),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = DefaultModelResponse::decode(body.as_ref()).unwrap();
    assert_eq!(decoded.model, "");
}

#[tokio::test]
async fn available_models_forwards_non_user_scope_for_real_auth_and_rejects_local_auth() {
    use axum::{Router, body::to_bytes, routing::post};
    use tower::ServiceExt;

    let (dir, providers, _) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let upstream = official_upstream(b"admin-scope-reply".to_vec()).await;
    let app = Router::new()
        .route("/catalog", post(available_models))
        .layer(Extension(providers))
        .layer(Extension(CursorProxy::at(&upstream.url)))
        .layer(Extension(settings))
        .layer(Extension(OfficialCatalog::new()));

    let non_user_req = AvailableModelsRequest {
        for_automations: true,
        scope: 0,
        admin_settings_group_public_id: None,
    }
    .encode_to_vec();

    // Real auth forwards non-user scope upstream verbatim.
    let response = app
        .clone()
        .oneshot(
            Request::post("/catalog")
                .header(header::AUTHORIZATION, "Bearer real-token")
                .body(Body::from(non_user_req.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), b"admin-scope-reply");

    // Local-only auth rejects non-user scope.
    let response = app
        .oneshot(
            Request::post("/catalog")
                .header(
                    header::AUTHORIZATION,
                    crate::backend::local_cursor_authorization_for_test(),
                )
                .body(Body::from(non_user_req))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(!response.status().is_success());
}

#[test]
fn replace_state_normalizes_default_model() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = CatalogSettings::at(path.clone());

    let padded = CatalogState {
        default_model: Some("  custom:acme/gpt-5  ".into()),
        ..CatalogState::default()
    };
    settings.replace_state(padded).unwrap();
    assert_eq!(
        settings.default_model().as_deref(),
        Some("custom:acme/gpt-5"),
        "replace_state must trim padded default_model in memory"
    );
    assert_eq!(
        CatalogSettings::at(path.clone()).default_model().as_deref(),
        Some("custom:acme/gpt-5"),
        "replace_state must persist trimmed default_model to disk"
    );

    let whitespace = CatalogState {
        default_model: Some("   \t ".into()),
        ..CatalogState::default()
    };
    settings.replace_state(whitespace).unwrap();
    assert_eq!(
        settings.default_model(),
        None,
        "replace_state must normalize whitespace default_model to None"
    );
    assert_eq!(
        CatalogSettings::at(path.clone()).default_model(),
        None,
        "replace_state must persist cleared default_model to disk"
    );

    let empty = CatalogState {
        default_model: Some(String::new()),
        ..CatalogState::default()
    };
    settings.replace_state(empty).unwrap();
    assert_eq!(
        settings.default_model(),
        None,
        "replace_state must normalize empty default_model to None"
    );
    assert_eq!(
        CatalogSettings::at(path).default_model(),
        None,
        "reloaded empty default_model must be None"
    );
}

#[test]
fn concurrent_catalog_updates_serialize_and_keep_disk_in_sync() {
    use std::sync::Barrier;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let settings = Arc::new(CatalogSettings::at(path.clone()));
    let barrier = Arc::new(Barrier::new(3));

    let s1 = Arc::clone(&settings);
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        for _ in 0..20 {
            s1.set_default_model(Some("custom:acme/gpt-5".into()))
                .unwrap();
        }
    });

    let s2 = Arc::clone(&settings);
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        for _ in 0..20 {
            s2.set_auto_review_model(Some("custom:acme/reviewer".into()))
                .unwrap();
        }
    });

    let s3 = Arc::clone(&settings);
    let b3 = Arc::clone(&barrier);
    let t3 = std::thread::spawn(move || {
        b3.wait();
        for _ in 0..20 {
            s3.set_commit_message_model(Some("custom:acme/committer".into()))
                .unwrap();
        }
    });

    t1.join().unwrap();
    t2.join().unwrap();
    t3.join().unwrap();

    let reloaded = CatalogSettings::at(path);
    assert_eq!(
        settings.default_model().as_deref(),
        Some("custom:acme/gpt-5"),
        "default_model update must not be lost"
    );
    assert_eq!(
        settings.auto_review_model().as_deref(),
        Some("custom:acme/reviewer"),
        "auto_review_model update must not be lost"
    );
    assert_eq!(
        settings.commit_message_model().as_deref(),
        Some("custom:acme/committer"),
        "commit_message_model update must not be lost"
    );
    assert_eq!(
        reloaded.export_state(),
        settings.export_state(),
        "catalog.json on disk must match in-memory state after concurrent updates"
    );
}

async fn spawn_stallable_catalog_upstream(
    stall: Arc<std::sync::atomic::AtomicBool>,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use axum::{Router, routing::post};

    let stall_for_available = Arc::clone(&stall);
    let stall_for_usable = Arc::clone(&stall);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let app = Router::new()
            .route(
                "/available",
                post(move || {
                    let stall = Arc::clone(&stall_for_available);
                    async move {
                        if stall.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                        let payload = AvailableModelsAddition {
                            model_names: vec!["claude-4.5-opus".into()],
                            models: vec![AvailableModel {
                                name: "claude-4.5-opus".into(),
                                default_on: true,
                                ..Default::default()
                            }],
                            ..Default::default()
                        }
                        .encode_to_vec();
                        Response::new(Body::from(payload))
                    }
                }),
            )
            .route(
                "/usable",
                post(move || {
                    let stall = Arc::clone(&stall_for_usable);
                    async move {
                        if stall.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                        let payload = UsableModelsAddition {
                            models: vec![agent::ModelDetails {
                                model_id: "claude-4.5-opus".into(),
                                display_name: "Claude 4.5 Opus".into(),
                                ..Default::default()
                            }],
                        }
                        .encode_to_vec();
                        Response::new(Body::from(payload))
                    }
                }),
            );
        let _ = axum::serve(listener, app).await;
    });
    (upstream_url, server)
}

#[tokio::test]
async fn available_and_usable_models_fall_back_to_cache_promptly_on_upstream_timeout() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use axum::body::to_bytes;

    let (dir, providers, local_id) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let official_catalog =
        OfficialCatalog::with_cache_path(Some(dir.path().join("cursor-available-models.pb")));

    let stall = Arc::new(AtomicBool::new(false));
    let (upstream_url, server) = spawn_stallable_catalog_upstream(Arc::clone(&stall)).await;
    let proxy = CursorProxy::at(&upstream_url);
    let auth = "Bearer real-token-timeout-test";
    let warm = Duration::from_millis(120);
    let cold = Duration::from_millis(300);
    let post_auth = |path: &str| {
        Request::post(path)
            .header(header::AUTHORIZATION, auth)
            .body(Body::empty())
            .unwrap()
    };
    let call_available = || {
        available_models_with_timeouts(
            providers.clone(),
            proxy.clone(),
            Arc::clone(&settings),
            official_catalog.clone(),
            post_auth("/available"),
            warm,
            cold,
        )
    };
    let call_usable = || {
        usable_models_with_timeouts(
            providers.clone(),
            proxy.clone(),
            Arc::clone(&settings),
            official_catalog.clone(),
            post_auth("/usable"),
            warm,
            cold,
        )
    };

    assert_eq!(call_available().await.unwrap().status(), StatusCode::OK);
    assert_eq!(call_usable().await.unwrap().status(), StatusCode::OK);

    stall.store(true, Ordering::SeqCst);

    let avail_started = Instant::now();
    let avail_fallback = call_available().await.unwrap();
    assert!(avail_started.elapsed() < Duration::from_secs(2));
    assert_eq!(avail_fallback.status(), StatusCode::OK);
    let avail_body = to_bytes(avail_fallback.into_body(), usize::MAX)
        .await
        .unwrap();
    let avail_decoded = AvailableModelsAddition::decode(avail_body.as_ref()).unwrap();
    assert!(
        avail_decoded
            .model_names
            .contains(&"claude-4.5-opus".into())
    );
    assert!(avail_decoded.model_names.contains(&local_id));

    let usable_started = Instant::now();
    let usable_fallback = call_usable().await.unwrap();
    assert!(usable_started.elapsed() < Duration::from_secs(2));
    assert_eq!(usable_fallback.status(), StatusCode::OK);
    let usable_body = to_bytes(usable_fallback.into_body(), usize::MAX)
        .await
        .unwrap();
    let usable_decoded = UsableModelsAddition::decode(usable_body.as_ref()).unwrap();
    assert!(
        usable_decoded
            .models
            .iter()
            .any(|m| m.model_id == "claude-4.5-opus")
    );
    assert!(usable_decoded.models.iter().any(|m| m.model_id == local_id));

    server.abort();
}

#[tokio::test]
async fn available_models_cold_timeout_fails_closed_for_real_account() {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    let (dir, providers, _) = store_with_custom_chat_model();
    let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let official_catalog =
        OfficialCatalog::with_cache_path(Some(dir.path().join("cursor-available-models.pb")));

    let stall = Arc::new(AtomicBool::new(true));
    let (upstream_url, server) = spawn_stallable_catalog_upstream(stall).await;
    let proxy = CursorProxy::at(&upstream_url);

    let started = Instant::now();
    let outcome = available_models_with_timeouts(
        providers,
        proxy,
        settings,
        official_catalog,
        Request::post("/available")
            .header(header::AUTHORIZATION, "Bearer cold-real-token")
            .body(Body::empty())
            .unwrap(),
        Duration::from_millis(80),
        Duration::from_millis(180),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cold timeout must bound stalled upstream"
    );
    assert!(
        outcome.is_err(),
        "real account with no cached official catalog must still fail closed on timeout"
    );

    server.abort();
}

#[test]
fn per_model_default_context_and_effort_mark_default_variant_and_bump_revision() {
    let mut model = descriptor();
    model.context_window = Some(500_000);
    model.default_context = Some("500k".into());
    model.default_effort = Some("high".into());

    let available = available_plugin_model(&model, ContextPreset::K200, SmartModeClassifier::Off);
    let defaults: Vec<_> = available
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(defaults.len(), 1);
    assert_eq!(defaults[0].display_name, "Plugin Model");
    assert_eq!(defaults[0].is_default_max_config, Some(true));
    assert_eq!(
        defaults[0].variant_string_representation.as_deref(),
        Some("custom:test/model[context=500k,reasoning=high,fast=false]")
    );

    let default_effort_variant = available
        .variants
        .iter()
        .find(|variant| {
            variant.variant_string_representation.as_deref()
                == Some("custom:test/model[context=500k,reasoning=default,fast=false]")
        })
        .expect("default effort variant present");
    assert_eq!(default_effort_variant.is_default_non_max_config, None);
    assert!(default_effort_variant.display_name.contains("Default"));

    // Editing per-model presets bumps catalog_revision so Cursor refreshes.
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let settings = CatalogSettings::at(dir.path().join("catalog.json"));
    let (pid, _) = providers
        .create_provider(
            "Relay",
            "https://relay.example/v1",
            crate::providers::ProtocolKind::Anthropic,
            Some("main"),
            Some("sk-preset-rev"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "claude-opus".into(),
                display_name: "Claude Opus".into(),
                context_window: Some(500_000),
                ..Default::default()
            }],
        )
        .unwrap();
    let rev_before = catalog_revision(&providers, &settings);
    providers
        .update_models(
            &pid,
            vec![crate::providers::ModelUpdate {
                model_id: "claude-opus".into(),
                display_name: "Claude Opus".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: Some(500_000),
                price: None,
                efforts: None,
                default_context: Some("500k".into()),
                default_effort: Some("high".into()),
                fast: true,
                default_fast: false,
                call_id_policy: crate::providers::CallIdPolicy::default(),
                system_prompt: None,
                headers: Vec::new(),
                extra_params: None,
            }],
        )
        .unwrap();
    assert_ne!(rev_before, catalog_revision(&providers, &settings));
}

#[test]
fn per_model_default_presets_support_custom_window_none_effort_and_fallback() {
    let mut custom = descriptor();
    custom.context_window = Some(128_000);
    custom.default_context = Some("128000".into());
    custom.default_effort = Some("none".into());
    let custom_avail =
        available_plugin_model(&custom, ContextPreset::K200, SmartModeClassifier::Off);
    let custom_default = custom_avail
        .variants
        .iter()
        .find(|variant| variant.is_default_non_max_config == Some(true))
        .expect("custom default variant");
    assert_eq!(
        custom_default.variant_string_representation.as_deref(),
        Some("custom:test/model[context=128000,reasoning=none,fast=false]")
    );

    // Unsupported presets fall back cleanly to global default context and "default" effort.
    let mut unsupported = descriptor();
    unsupported.context_window = Some(200_000);
    unsupported.efforts = Some(vec!["low".into(), "medium".into()]);
    unsupported.default_context = Some("1m".into());
    unsupported.default_effort = Some("xhigh".into());
    let fallback_avail =
        available_plugin_model(&unsupported, ContextPreset::K200, SmartModeClassifier::Off);
    let fallback_default = fallback_avail
        .variants
        .iter()
        .find(|variant| variant.is_default_non_max_config == Some(true))
        .expect("fallback default variant");
    assert_eq!(
        fallback_default.variant_string_representation.as_deref(),
        Some("custom:test/model[context=200k,reasoning=default,fast=false]")
    );
}

#[test]
fn per_model_default_fast_switches_default_variant_and_falls_back_when_unsupported() {
    // default_fast = false preserves existing behavior (default variant is fast=false).
    let standard =
        available_plugin_model(&descriptor(), ContextPreset::K200, SmartModeClassifier::Off);
    let standard_defaults: Vec<_> = standard
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(
        standard_defaults.len(),
        1,
        "exactly one standard default variant"
    );
    assert_eq!(
        standard_defaults[0]
            .variant_string_representation
            .as_deref(),
        Some("custom:test/model[context=200k,reasoning=default,fast=false]"),
        "default_fast=false must keep fast=false as default variant"
    );

    // default_fast = true with fast = true selects the fast=true variant as sole default.
    let mut fast_default_model = descriptor();
    fast_default_model.context_window = Some(500_000);
    fast_default_model.default_context = Some("500k".into());
    fast_default_model.default_effort = Some("high".into());
    fast_default_model.fast = true;
    fast_default_model.default_fast = true;
    let fast_avail = available_plugin_model(
        &fast_default_model,
        ContextPreset::K200,
        SmartModeClassifier::Off,
    );
    let fast_defaults: Vec<_> = fast_avail
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(
        fast_defaults.len(),
        1,
        "exactly one default variant when default_fast is true"
    );
    assert_eq!(
        fast_defaults[0].is_default_max_config,
        Some(true),
        "default max config must match default_fast"
    );
    assert_eq!(
        fast_defaults[0].variant_string_representation.as_deref(),
        Some("custom:test/model[context=500k,reasoning=high,fast=true]"),
        "default variant must select fast=true when default_fast is enabled"
    );
    assert!(
        fast_defaults[0].display_name.contains("Fast"),
        "fast default variant must still display Fast label"
    );
    let non_fast_variant = fast_avail
        .variants
        .iter()
        .find(|variant| {
            variant.variant_string_representation.as_deref()
                == Some("custom:test/model[context=500k,reasoning=high,fast=false]")
        })
        .expect("non-fast variant present");
    assert_eq!(
        non_fast_variant.is_default_non_max_config, None,
        "fast=false variant must not be marked default when default_fast is true"
    );
    assert_eq!(
        non_fast_variant.is_default_max_config, None,
        "fast=false variant must not be marked max default when default_fast is true"
    );

    // Illegal combination (fast = false, default_fast = true) falls back safely to fast = false.
    let mut illegal = descriptor();
    illegal.fast = false;
    illegal.default_fast = true;
    let illegal_avail =
        available_plugin_model(&illegal, ContextPreset::K200, SmartModeClassifier::Off);
    let illegal_defaults: Vec<_> = illegal_avail
        .variants
        .iter()
        .filter(|variant| variant.is_default_non_max_config == Some(true))
        .collect();
    assert_eq!(
        illegal_defaults.len(),
        1,
        "illegal fast=false + default_fast=true must still produce one default variant"
    );
    assert_eq!(
        illegal_defaults[0].variant_string_representation.as_deref(),
        Some("custom:test/model[context=200k,reasoning=default,fast=false]"),
        "illegal fast=false + default_fast=true must fall back to fast=false"
    );
}

#[test]
fn toggling_per_model_default_fast_bumps_catalog_revision() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let settings = CatalogSettings::at(dir.path().join("catalog.json"));
    let (pid, _) = providers
        .create_provider(
            "Relay",
            "https://relay.example/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("main"),
            Some("sk-fast-rev"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                fast: true,
                default_fast: false,
                ..Default::default()
            }],
        )
        .unwrap();
    let rev_before = catalog_revision(&providers, &settings);
    providers
        .update_models(
            &pid,
            vec![crate::providers::ModelUpdate {
                model_id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: None,
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: true,
                default_fast: true,
                call_id_policy: crate::providers::CallIdPolicy::default(),
                system_prompt: None,
                headers: Vec::new(),
                extra_params: None,
            }],
        )
        .unwrap();
    assert_ne!(
        rev_before,
        catalog_revision(&providers, &settings),
        "toggling default_fast must change catalog_revision"
    );
}
