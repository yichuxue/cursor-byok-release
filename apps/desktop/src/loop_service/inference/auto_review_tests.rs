use super::*;

async fn next_prompt_metadata(
    service: &InferenceService,
    model_id: &str,
    request_id: &str,
) -> pb::RunInferencePromptModelMetadata {
    let make_run_request = || pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "conv-ar".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: model_id.to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };

    let InferenceRoute::Local(run) = service
        .begin(request_id, &make_run_request())
        .await
        .unwrap()
    else {
        panic!("expected local run");
    };
    let (mut receiver, _sub) = service.subscribe(request_id.into(), Arc::clone(&run));
    run.append(0, make_run_request()).await.unwrap();
    let frame = receiver.recv().await.unwrap();
    let ready: pb::RunInferenceServerMessage = protocol::decode_unary(&frame).unwrap();
    let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
        panic!("expected RunReady");
    };
    ready.prompt_model_metadata.unwrap()
}

struct TestHarness {
    _root: tempfile::TempDir,
    providers: ProviderStore,
    pid: String,
    full_id: String,
    auto_review_tx: tokio::sync::watch::Sender<Option<String>>,
    ask_tx: tokio::sync::watch::Sender<AskQuestionSettings>,
    subagent_tx: tokio::sync::watch::Sender<SubagentMode>,
    service: InferenceService,
}

fn setup_test_service() -> TestHarness {
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "acme",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-secret-1234"),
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
    let full_id = format!("custom:{pid}/gpt-5");
    let (_default_tx, default_rx) = tokio::sync::watch::channel(None);
    let (_hide_official_tx, hide_official_rx) = tokio::sync::watch::channel(false);
    let (auto_review_tx, rx) = tokio::sync::watch::channel(Some(full_id.clone()));
    let (ask_tx, ask_rx) = tokio::sync::watch::channel(AskQuestionSettings::default());
    let (subagent_tx, subagent_rx) = tokio::sync::watch::channel(SubagentMode::default());
    let (_side_tx, side_rx) =
        tokio::sync::watch::channel(crate::harness::GrokSideCallModels::default());
    let service = InferenceService::with_settings(
        providers.clone(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
        default_rx,
        hide_official_rx,
        rx,
        ask_rx,
        subagent_rx,
        side_rx,
    );
    TestHarness {
        _root: root,
        providers,
        pid,
        full_id,
        auto_review_tx,
        ask_tx,
        subagent_tx,
        service,
    }
}

#[tokio::test]
async fn active_auto_review_model_enables_smart_mode_classifier_in_run_ready() {
    let TestHarness {
        _root,
        providers,
        pid,
        full_id,
        auto_review_tx: tx,
        service,
        ..
    } = setup_test_service();

    let metadata = next_prompt_metadata(&service, &full_id, "ar-enabled").await;
    assert_eq!(metadata.smart_mode_classifier_mode, Some(true));
    assert_eq!(metadata.smart_mode_classifier_shadow_mode, Some(false));
    assert_eq!(metadata.smart_mode_classifier_invoked_files, Some(true));

    // Selecting a missing model disables the classifier bits safely.
    let _ = tx.send(Some("custom:missing/model".into()));
    let metadata2 = next_prompt_metadata(&service, &full_id, "ar-missing").await;
    assert_eq!(metadata2.smart_mode_classifier_mode, None);

    // Selecting a System One decision model also activates the classifier bits.
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "typesafe/jev-1.14".into(),
                display_name: "Jev 1.14".into(),
                protocol: Some(crate::providers::ProtocolKind::SystemOne),
                ..Default::default()
            }],
        )
        .unwrap();
    let _ = tx.send(Some(format!("custom:{pid}/typesafe/jev-1.14")));
    let metadata3 = next_prompt_metadata(&service, &full_id, "ar-system-one").await;
    assert_eq!(metadata3.smart_mode_classifier_mode, Some(true));
    assert_eq!(metadata3.smart_mode_classifier_shadow_mode, Some(false));
    assert_eq!(metadata3.smart_mode_classifier_invoked_files, Some(true));
}

#[tokio::test]
async fn live_ask_question_settings_update_takes_effect_on_next_run() {
    let TestHarness {
        full_id,
        ask_tx,
        service,
        ..
    } = setup_test_service();

    let metadata = next_prompt_metadata(&service, &full_id, "ask-default").await;
    assert_eq!(
        metadata
            .agent_mode_configs
            .iter()
            .filter(|c| c.enable_ask_question_tool)
            .map(|c| c.mode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["agent", "plan"]
    );
    assert!(
        !metadata
            .ask_question_config
            .as_ref()
            .unwrap()
            .auto_reject_first
    );

    let _ = ask_tx.send(AskQuestionSettings {
        enabled_modes: vec![crate::loop_service::AskQuestionMode::Plan],
        anti_tool_description: false,
        guidance: crate::loop_service::AskQuestionGuidance::Full,
        anti_user_rule: true,
        anti_system_reminder: true,
        auto_reject_first: true,
    });
    let ask_updated = next_prompt_metadata(&service, &full_id, "ask-updated").await;
    assert_eq!(
        ask_updated
            .agent_mode_configs
            .iter()
            .filter(|c| c.enable_ask_question_tool)
            .map(|c| c.mode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["plan"]
    );
    assert!(
        ask_updated
            .ask_question_config
            .as_ref()
            .unwrap()
            .auto_reject_first
    );
    assert!(
        ask_updated
            .feature_flags
            .contains_key("askQuestionSystemPromptGuidance")
    );
    assert!(
        ask_updated
            .feature_flags
            .contains_key("enableAntiAskQuestionUserRule")
    );
    assert!(
        ask_updated
            .feature_flags
            .contains_key("enableAntiAskQuestionSysReminder")
    );
    assert!(
        !ask_updated
            .feature_flags
            .contains_key("enableAntiAskQuestionToolDescription")
    );
}

#[tokio::test]
async fn live_subagent_mode_update_takes_effect_on_next_run() {
    let TestHarness {
        full_id,
        subagent_tx,
        service,
        ..
    } = setup_test_service();

    let sync_meta = next_prompt_metadata(&service, &full_id, "subagent-sync").await;
    assert!(
        !sync_meta
            .feature_flags
            .contains_key("defaultSubagentsRunInBackground")
    );
    assert_eq!(
        sync_meta.feature_flags["enableAwaitForSubagents"].value,
        Some(pb::run_inference_flag_value::Value::BoolValue(false))
    );

    let _ = subagent_tx.send(SubagentMode::Async);
    let async_meta = next_prompt_metadata(&service, &full_id, "subagent-async").await;
    assert_eq!(
        async_meta.feature_flags["defaultSubagentsRunInBackground"].value,
        Some(pb::run_inference_flag_value::Value::BoolValue(true))
    );
    assert_eq!(
        async_meta.feature_flags["enableAwaitForSubagents"].value,
        Some(pb::run_inference_flag_value::Value::BoolValue(true))
    );
}
