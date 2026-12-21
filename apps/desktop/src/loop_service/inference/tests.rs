use super::*;
use crate::provider::ModelEvent;

/// Family bits follow the folded vendor rather than the model's name: a
/// Claude model on an OpenAI-branded gateway is still Anthropic's tool
/// shape, and no folded vendor may claim the Composer family.
#[test]
fn prompt_model_metadata_family_bits_follow_the_folded_vendor() {
    let cases = [
        ("magpie", "claude-sonnet-4.5", "Sonnet 4.5", true, false),
        ("openai", "claude-opus-5-5", "Opus 5.5", true, false),
        ("magpie", "gpt-5-codex", "GPT-5 Codex", false, true),
        ("google", "gemini-3-pro", "Gemini 3 Pro", false, false),
        ("xai", "grok-4.6", "Grok 4.6", false, false),
    ];
    let ask_question = AskQuestionSettings::default();
    for (provider_type, model_id, display_name, claude, gpt5) in cases {
        let local = LocalModel {
            display_name: display_name.into(),
            model_id: model_id.into(),
            provider_type: provider_type.into(),
        };
        let metadata = run_setup(Some(&local), &[], &ask_question)
            .prompt_model_metadata(&pb::RunInferenceRunRequest::default(), None);
        assert_eq!(metadata.is_claude_4x, claude, "{display_name}");
        assert_eq!(metadata.is_sonnet4, claude && model_id.contains("sonnet"));
        assert_eq!(metadata.is_gpt5, gpt5, "{display_name}");
        assert_eq!(metadata.is_gpt5_family, gpt5, "{display_name}");
    }
}

/// Generation bits are a pure wire copy on the client, so the handshake
/// has to send the pair the prompt paragraphs actually gate on (Opus 5.5
/// needs both `is_opus5` and `is_opus55`) and must not light a neighbouring
/// generation. See `docs/protocol/cursor-prompt-model-metadata.md` §3 / §6.
#[test]
fn prompt_model_metadata_advertises_generation_bits() {
    let cases = [
        (
            "claude-sonnet-4.5",
            "Sonnet 4.5",
            [true, false, false, false, false, false, false, false, false],
        ),
        (
            "claude-opus-4-6",
            "Opus 4.6",
            [false, false, true, false, false, false, false, false, false],
        ),
        (
            "claude-opus-5-5",
            "Opus 5.5",
            [false, false, false, false, true, true, false, false, false],
        ),
        (
            "gemini-3-pro",
            "Gemini 3 Pro",
            [false, false, false, false, false, false, true, false, false],
        ),
        (
            "gpt-5.1",
            "GPT-5.1",
            [false, false, false, false, false, false, false, true, false],
        ),
        (
            "gpt-5.6",
            "GPT-5.6",
            [false, false, false, false, false, false, false, false, true],
        ),
        (
            "gpt-5-codex",
            "GPT-5 Codex",
            [
                false, false, false, false, false, false, false, false, false,
            ],
        ),
    ];
    let ask_question = AskQuestionSettings::default();
    for (model_id, display_name, expected) in cases {
        let local = LocalModel {
            display_name: display_name.into(),
            model_id: model_id.into(),
            provider_type: "magpie".into(),
        };
        let metadata = run_setup(Some(&local), &[], &ask_question)
            .prompt_model_metadata(&pb::RunInferenceRunRequest::default(), None);
        let got = [
            metadata.is_sonnet45,
            metadata.is_opus45,
            metadata.is_opus46,
            metadata.is_opus48,
            metadata.is_opus5,
            metadata.is_opus55,
            metadata.is_gemini3,
            metadata.is_gpt51,
            metadata.is_gpt56,
        ];
        assert_eq!(got, expected, "{display_name}");
        assert!(!metadata.is_composer_matterhorn, "{display_name}");
        assert!(
            metadata.reasoning_effort.is_none(),
            "{display_name}: effort stays unset"
        );
    }
}

/// The client fails the whole run when `vendor` is not one it knows, so
/// every plugin model must fold into an allowlisted label. The family is
/// read from the provider type, the plugin's model id and the display name;
/// anything unrecognised lands on `openai`, never `unknown`. The fold
/// itself is `model_vendor::tests`; this locks the wire value and the
/// prompt version it travels with.
#[test]
fn prompt_model_metadata_sends_allowlisted_vendors_and_prompt_versions() {
    let cases = [
        ("Anthropic", "Claude Opus 5.5", "latest"),
        ("Claude Sonnet", "Claude Sonnet 5.5", "latest"),
        ("claude-haiku-4.5", "Claude Haiku 4.5", "haiku"),
        ("Composer 2.5 Fast", "composer-2.5", "cursor-0226"),
        ("Vega", "vega-fast", "cursor-0226"),
        ("openai", "GPT-6 Astra", "latest"),
        ("google", "Gemini 3 Pro", "latest"),
        ("xai", "Grok 4.6", "cursor-0226"),
        ("zai", "GLM-5.3", "latest"),
        ("magpie", "DeepSeek V4.1", "latest"),
    ];
    let ask_question = AskQuestionSettings::default();
    for (model_id, display_name, prompt_version) in cases {
        let local = LocalModel {
            display_name: display_name.into(),
            model_id: model_id.into(),
            provider_type: "plugin".into(),
        };
        let metadata = run_setup(Some(&local), &[], &ask_question)
            .prompt_model_metadata(&pb::RunInferenceRunRequest::default(), None);
        assert!(
            ["anthropic", "openai", "google", "xai", "zai"].contains(&metadata.vendor.as_str()),
            "{display_name}: {} is outside the client allowlist",
            metadata.vendor
        );
        assert_eq!(metadata.prompt_version, prompt_version, "{display_name}");
        // A prompt version alone must not switch the client to Cursor's
        // DSV3 harness; see `docs/protocol/cursor-prompt-model-metadata.md` §9.
        assert!(!metadata.use_dsv3_harness, "{display_name}");
        assert!(!metadata.is_composer_matterhorn, "{display_name}");
    }
}

/// The client takes its unified config while `use_dsv3_harness` is off, and
/// that config only reads `self_identity_name` for the "powered by …" line.
/// `persona` must still be an allowlisted value in case the DSV3 branch is
/// ever enabled, and both stay constant across models so the system prefix
/// never moves. See `docs/protocol/cursor-prompt-model-metadata.md` §12.
#[test]
fn prompt_model_metadata_keeps_the_identity_fields_constant() {
    let models = [
        ("magpie", "deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
        ("anthropic", "claude-opus-5-5", "Claude Opus 5.5"),
        ("xai", "grok-4.6-fast", "Grok 4.6"),
        ("magpie", "matterhorn", "Matterhorn"),
        ("", "", ""),
    ];
    let ask_question = AskQuestionSettings::default();
    for (provider_type, model_id, display_name) in models {
        let local = LocalModel {
            display_name: display_name.into(),
            model_id: model_id.into(),
            provider_type: provider_type.into(),
        };
        let metadata = run_setup(Some(&local), &[], &ask_question)
            .prompt_model_metadata(&pb::RunInferenceRunRequest::default(), None);
        assert_eq!(metadata.persona, "auto", "{display_name}");
        assert_eq!(metadata.self_identity_name, "Cursor", "{display_name}");
    }
}

#[test]
fn invocation_cancellation_propagates_from_the_run() {
    let run = CancellationToken::new();
    let invocation = run.child_token();
    assert!(!invocation.is_cancelled());
    run.cancel();
    assert!(invocation.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn the_last_subscription_cancels_a_disconnected_run_after_its_grace_period() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let (sender, _receiver) = mpsc::channel(1);
    let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conversation", SERVED_MODEL_ID));
    service
        .state
        .lock()
        .insert("run".into(), InferenceRoute::Local(Arc::clone(&run)));
    let (_receiver, subscription) = service.subscribe("run".into(), Arc::clone(&run));
    drop(subscription);
    tokio::task::yield_now().await;
    assert!(!run.cancellation.is_cancelled());
    let (_receiver, subscription) = service.subscribe("run".into(), Arc::clone(&run));
    tokio::time::advance(DISCONNECTED_RUN_GRACE).await;
    tokio::task::yield_now().await;
    assert!(
        !run.cancellation.is_cancelled(),
        "reconnecting must keep the run alive"
    );
    drop(subscription);
    tokio::task::yield_now().await;
    assert!(!run.cancellation.is_cancelled());
    tokio::time::advance(DISCONNECTED_RUN_GRACE).await;
    tokio::task::yield_now().await;
    assert!(run.cancellation.is_cancelled());
    assert!(run.output.is_closed());
    assert!(service.route("run").is_none());
}

#[tokio::test]
async fn pending_route_is_shared_by_retries_and_followups_but_not_unrelated_ids() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let (release, blocked) = tokio::sync::oneshot::channel();
    let mut owner = std::pin::pin!(service.begin_with("a", async { blocked.await.unwrap() }));
    assert!(futures_util::poll!(&mut owner).is_pending());
    let mut retry = std::pin::pin!(service.begin_with("a", async { panic!("double start") }));
    let mut frame = std::pin::pin!(service.followup_route("a"));
    assert!(futures_util::poll!(&mut retry).is_pending());
    assert!(futures_util::poll!(&mut frame).is_pending());
    assert!(service.followup_route("unrelated").await.unwrap().is_none());
    let (input, _receiver) = mpsc::channel(1);
    let (run, _gap_rx) = Run::new(input, RunOptions::empty("conversation", SERVED_MODEL_ID));
    release
        .send(Ok(InferenceRoute::Local(Arc::clone(&run))))
        .unwrap();
    for route in [
        owner.await.unwrap(),
        retry.await.unwrap(),
        frame.await.unwrap().unwrap(),
    ] {
        assert!(matches!(route, InferenceRoute::Local(local) if Arc::ptr_eq(&local, &run)));
    }
}

#[tokio::test]
async fn failed_or_cancelled_route_wakes_followers_and_allows_fresh_start() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    for cancel in [false, true] {
        let (release, blocked) = tokio::sync::oneshot::channel();
        let mut owner = Box::pin(service.begin_with("a", async { blocked.await.unwrap() }));
        assert!(futures_util::poll!(&mut owner).is_pending());
        let mut follower = std::pin::pin!(service.followup_route("a"));
        assert!(futures_util::poll!(&mut follower).is_pending());
        if cancel {
            drop(owner);
        } else {
            release
                .send(Err(Error::Runtime("lookup failed".into())))
                .unwrap();
            assert_eq!(owner.await.unwrap_err().to_string(), "lookup failed");
        }
        // A retry can finish before the follower is next polled: the follower
        // must still receive its original generation's error.
        let retry = service
            .begin_with("a", async { Ok(InferenceRoute::Upstream) })
            .await
            .unwrap();
        assert!(matches!(retry, InferenceRoute::Upstream));
        assert_eq!(
            follower.await.unwrap_err().to_string(),
            if cancel {
                "run was cancelled"
            } else {
                "lookup failed"
            }
        );
        service.finish("a");
    }
}

#[tokio::test(start_paused = true)]
async fn wait_route_times_out_when_no_bidi_append_arrives() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let mut waiting = std::pin::pin!(service.wait_route("missing"));
    tokio::select! {
        biased;
        result = &mut waiting => panic!("wait_route resolved too early: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    tokio::time::advance(RUN_HANDSHAKE_TIMEOUT).await;
    let error = waiting.await.expect_err("must time out");
    assert!(matches!(error, Error::Timeout(_)), "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_local_run_without_a_subscriber_expires_after_the_handshake() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let route = service
        .begin("orphaned", &custom_run_message())
        .await
        .unwrap();
    let InferenceRoute::Local(run) = route else {
        panic!("plugin model must start a local run");
    };
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(service.route("orphaned").is_some());
    assert!(!run.cancellation.is_cancelled());
    tokio::time::advance(RUN_HANDSHAKE_TIMEOUT).await;
    for _ in 0..32 {
        if run.cancellation.is_cancelled() && service.route("orphaned").is_none() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(run.cancellation.is_cancelled());
    assert!(run.output.is_closed());
    assert!(service.route("orphaned").is_none());
}

#[tokio::test(start_paused = true)]
async fn subscribing_before_the_handshake_deadline_keeps_the_run() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let route = service
        .begin("subscribed", &custom_run_message())
        .await
        .unwrap();
    let InferenceRoute::Local(run) = route else {
        panic!("plugin model must start a local run");
    };
    let (_receiver, subscription) = service.subscribe("subscribed".into(), Arc::clone(&run));
    tokio::time::advance(RUN_HANDSHAKE_TIMEOUT).await;
    tokio::task::yield_now().await;
    assert!(
        !run.cancellation.is_cancelled(),
        "an attached SSE stream must outlive the handshake deadline"
    );
    assert!(service.route("subscribed").is_some());
    drop(subscription);
}

#[tokio::test(start_paused = true)]
async fn finishing_an_unsubscribed_run_retains_replay_for_finished_ttl_then_reaps() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let start = custom_run_message();
    let route = service
        .begin("finished-unsubscribed", &start)
        .await
        .unwrap();
    let InferenceRoute::Local(run) = route else {
        panic!("plugin model must start a local run");
    };
    run.append(0, start).await.unwrap();
    run.append(
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                pb::RunInferenceFinishRun {
                    aborted: false,
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        tokio::task::yield_now().await;
        if run.output.is_closed() || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(run.output.is_closed());
    // Route and replay history stay available after FinishRun so a late SSE
    // reader can replay RunReady + EndStream.
    assert!(
        service.route("finished-unsubscribed").is_some(),
        "finished run must remain routable during FINISHED_TTL"
    );
    let (mut late_rx, late_sub) =
        service.subscribe("finished-unsubscribed".into(), Arc::clone(&run));
    let first = late_rx.recv().await.expect("replayed RunReady");
    let first_msg: pb::RunInferenceServerMessage = protocol::decode_unary(&first).unwrap();
    assert!(matches!(
        first_msg.message,
        Some(pb::run_inference_server_message::Message::RunReady(_))
    ));
    let terminal = late_rx.recv().await.expect("replayed EndStream");
    assert!(protocol::chunk_ends_stream(&terminal));
    assert!(late_rx.recv().await.is_none());
    drop(late_sub);

    // Once FINISHED_TTL elapses, history expires and the route is reaped.
    tokio::time::advance(FINISHED_TTL).await;
    for _ in 0..32 {
        if service.route("finished-unsubscribed").is_none() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        service.route("finished-unsubscribed").is_none(),
        "finished run must be reaped after FINISHED_TTL"
    );
    assert!(!run.output.has_history());
}

fn custom_run_message() -> pb::RunInferenceClientMessage {
    pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "conversation".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: SERVED_MODEL_ID.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    }
}

const SERVED_MODEL_ID: &str = "custom:missing/model";

fn run_setup<'a>(
    model: Option<&'a LocalModel>,
    models: &'a [CatalogModel],
    ask_question: &'a AskQuestionSettings,
) -> RunSetup<'a> {
    static DEFAULT_SIDE_CALLS: GrokSideCallModels = GrokSideCallModels {
        session_summary: None,
        session_summary_reasoning_effort: None,
        prompt_suggestions: None,
        prompt_suggestions_reasoning_effort: None,
    };
    static EMPTY_RESERVED: std::sync::LazyLock<HashSet<String>> =
        std::sync::LazyLock::new(HashSet::new);
    static EMPTY_STATE: std::sync::LazyLock<Mutex<HashMap<String, InferenceRoute>>> =
        std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
    static EMPTY_WEAK: std::sync::LazyLock<Weak<Run>> = std::sync::LazyLock::new(Weak::new);
    RunSetup {
        run_id: "run",
        conversation_id: "conversation",
        model_id: SERVED_MODEL_ID,
        models,
        model,
        official: &[],
        reserved: &EMPTY_RESERVED,
        task_catalog: "",
        auto_review_active: false,
        ask_question,
        subagent_mode: SubagentMode::default(),
        grok_side_call_models: &DEFAULT_SIDE_CALLS,
        state: &EMPTY_STATE,
        run: &EMPTY_WEAK,
    }
}

/// `resolved_model` is what the client copies into every later
/// `invoke_model`, tool RPC and attribution label, so it must name the
/// model this run serves. A Task call that named the model by display name
/// still gets the configured plugin id back.
#[test]
fn run_ready_declares_the_served_model_not_the_requested_display_name() {
    let local = LocalModel {
        display_name: "Deepseek V4.1 Flash".into(),
        model_id: "deepseek-v4.1-flash".into(),
        provider_type: "magpie".into(),
    };
    let request = pb::RunInferenceRunRequest {
        requested_model: Some(pb::InferenceRequestedModel {
            model_id: "Deepseek V4.1 Flash".into(),
            max_mode: true,
            parameters: vec![
                pb::InferenceModelParameterValue {
                    id: "context".into(),
                    value: "356k".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "reasoning".into(),
                    value: "high".into(),
                },
            ],
            built_in_model: false,
        }),
        ..Default::default()
    };
    let ask_question = AskQuestionSettings::default();
    let ready = run_setup(Some(&local), &[], &ask_question).run_ready_defaults(&request);
    let resolved = ready.resolved_model.expect("RunReady must carry a model");
    assert_eq!(resolved.model_id, SERVED_MODEL_ID);
    // The client derives context window and reasoning effort from these
    // parameters, so resolving the id must not drop or rewrite them.
    assert_eq!(
        resolved.parameters,
        request.requested_model.unwrap().parameters
    );
    assert!(resolved.max_mode);
    assert_eq!(
        ready.routed_model_display_name.as_deref(),
        Some("Deepseek V4.1 Flash")
    );
}

/// A run must never answer `RunReady` without a model: the client treats a
/// missing `resolved_model` as a failed attempt.
#[test]
fn run_ready_always_names_the_served_model() {
    let ask_question = AskQuestionSettings::default();
    let ready = run_setup(None, &[], &ask_question)
        .run_ready_defaults(&pb::RunInferenceRunRequest::default());
    assert_eq!(
        ready.resolved_model.map(|model| model.model_id),
        Some(SERVED_MODEL_ID.into())
    );
    assert!(ready.routed_model_display_name.is_none());
}

/// Cursor's `KNOWN_SELF_SUMMARY_FLAVORS` only accepts four values and falls
/// back to `generic` for anything else; pair the model-derived flavor with
/// `self_summary_include_transcript = true` so every flavor carries
/// transcript or segment continuity after compaction.
#[test]
fn run_ready_advertises_allowlisted_self_summary_flavor_and_transcript() {
    let cases = [
        (
            "claude-sonnet-4.5",
            "Claude Sonnet 4.5",
            "anthropic-explicit",
        ),
        ("gpt-5.4", "GPT-5.4", "openai-compact"),
        ("grok-4.6-fast", "Grok 4.6", "xai-compact"),
        ("deepseek-v4.1-flash", "Deepseek V4.1 Flash", "generic"),
        ("gemini-3-pro", "Gemini 3 Pro", "generic"),
    ];
    let ask_question = AskQuestionSettings::default();
    let request = pb::RunInferenceRunRequest::default();
    for (model_id, display_name, expected) in cases {
        let local = LocalModel {
            display_name: display_name.into(),
            model_id: model_id.into(),
            provider_type: "magpie".into(),
        };
        let ready = run_setup(Some(&local), &[], &ask_question).run_ready_defaults(&request);
        assert!(ready.supports_self_summary, "{model_id}");
        assert!(ready.self_summary_include_transcript, "{model_id}");
        assert_eq!(
            ready.self_summary_flavor.as_deref(),
            Some(expected),
            "{model_id}"
        );
    }
    let fallback = run_setup(None, &[], &ask_question).run_ready_defaults(&request);
    assert!(fallback.supports_self_summary);
    assert!(fallback.self_summary_include_transcript);
    assert_eq!(fallback.self_summary_flavor.as_deref(), Some("generic"));
}

/// `request_compression` / `accepts_delta_invocations` / `prompt_cache_refill`
/// stay unadvertised on purpose: this loop's write direction is
/// `BidiAppend` on `127.0.0.1`, so compressed, delta or resumption bodies
/// would only add a decode branch that `start_invocation` rejects, with no
/// observable gain over sending the full request. See
/// `apps/desktop/docs/RUN_READY_PARITY.md` §C. The client never opts in
/// from its side: every one of these is gated on the server's `run_ready`
/// bit.
///
/// `config_fingerprint` (17) and `thinking_notes` (20) are the same kind of
/// deliberate omission: the fingerprint only feeds speculative pre-writes
/// (the client requires a non-empty cached value before it pre-writes, and
/// this loop never accepts an invocation before `run_ready`), and
/// `thinking_notes` only drives the voice-call narration invocations which
/// this loop would forward to a plugin provider without a consumer.
#[test]
fn run_ready_never_advertises_compression_delta_or_refill() {
    let request = pb::RunInferenceRunRequest {
        supports_delta_invocations: true,
        speculative_invocations: true,
        ..Default::default()
    };
    let ask_question = AskQuestionSettings::default();
    let ready = run_setup(None, &[], &ask_question).run_ready_defaults(&request);
    assert!(ready.request_compression.is_none());
    assert!(!ready.accepts_delta_invocations);
    assert!(ready.prompt_cache_refill.is_none());
    assert!(
        ready.config_fingerprint.is_empty(),
        "the default RunReady has an empty config fingerprint"
    );
    assert!(ready.thinking_notes.is_none());
}

/// A plugin model can be named anything, including a Composer slug, so the
/// family bits stay off no matter what the display name looks like. If
/// any of them ever turns true the client switches to Cursor's DSV3
/// prompt, tool names and MCP shape instead of this loop's.
#[test]
fn prompt_model_metadata_never_claims_a_composer_family() {
    let models = [
        "Composer 2.5 Fast",
        "composer-2-6",
        "Vega",
        "Grok 4.6",
        "Matterhorn",
    ];
    let ask_question = AskQuestionSettings::default();
    for display_name in models {
        let local = LocalModel {
            display_name: display_name.into(),
            model_id: format!("{display_name}-plugin-id"),
            provider_type: "plugin".into(),
        };
        let setup = run_setup(Some(&local), &[], &ask_question);
        let request = pb::RunInferenceRunRequest::default();
        let metadata = setup.prompt_model_metadata(&request, Some(200_000));
        // `vendor` now follows the family, so assert the allowlist instead
        // of one label; the point here is the Composer bits stay off.
        assert!(
            ["anthropic", "openai", "google", "xai"].contains(&metadata.vendor.as_str()),
            "{display_name}: {} is outside the client allowlist",
            metadata.vendor
        );
        // The slug family does select the `cursor-0226` prompt version, but
        // that alone must not switch the client to Cursor's DSV3 harness.
        assert_eq!(metadata.prompt_version, "cursor-0226", "{display_name}");
        assert!(!metadata.is_composer1, "{display_name}");
        assert!(!metadata.is_composer15, "{display_name}");
        assert!(!metadata.is_composer2, "{display_name}");
        assert!(!metadata.is_composer_matterhorn, "{display_name}");
        assert!(!metadata.is_grok45_product_prompt, "{display_name}");
        assert!(!metadata.is_grok46_product_prompt, "{display_name}");
        assert!(!metadata.is_raw_training_slug, "{display_name}");
        assert!(!metadata.use_dsv3_harness, "{display_name}");
        // Remaining shape-changing flags must never ride along on a
        // Composer-named model: they would rewrite the prompt prefix or
        // swap to a different harness. `dynamicToolProfile` is advertised
        // on purpose (`final`); `disableBackgroundTaskFollowUp` is the
        // managed-local fallback (`false`), pinned in
        // `prompt_model_metadata_advertises_the_run_ready_flags`.
        for key in [
            "userMessageTimestamps",
            "useMinimalHarness",
            "enableComposer2CustomUserRules",
        ] {
            assert!(
                !metadata.feature_flags.contains_key(key),
                "{display_name}: {key} decides tool and prompt shape too"
            );
        }
        assert_eq!(
            metadata.feature_flags["disableBackgroundTaskFollowUp"].value,
            Some(pb::run_inference_flag_value::Value::BoolValue(false)),
            "{display_name}: fallback is explicit false, not omitted"
        );
        // The handshake still names the served model, so this stays a
        // metadata-bit decision rather than a downgraded run.
        let ready = setup.run_ready_defaults(&request);
        assert!(ready.resolved_model.is_some(), "{display_name}");
    }
}

/// The advertised `feature_flags` map is what turns `promptConfig` on for
/// the client (an empty map makes it skip `promptConfig` and render the
/// verbose prompt). The exact key set is pinned in
/// `run_ready::tests::prompt_feature_flags_are_the_advertised_set`; this
/// test only checks the handshake actually wires that map through, plus
/// the line-number / loop-nudge bits that only take effect once
/// `promptConfig` exists. See `docs/protocol/cursor-feature-flags.md` §3.
#[test]
fn prompt_model_metadata_advertises_the_run_ready_flags() {
    let local = LocalModel {
        display_name: "Deepseek V4.1 Flash".into(),
        model_id: "deepseek-v4.1-flash".into(),
        provider_type: "magpie".into(),
    };
    let ask_question = AskQuestionSettings::default();
    let setup = run_setup(Some(&local), &[], &ask_question);
    let request = pb::RunInferenceRunRequest::default();
    let metadata = setup.prompt_model_metadata(&request, Some(200_000));

    assert_eq!(
        metadata.feature_flags,
        run_ready::prompt_feature_flags(&ask_question, SubagentMode::default())
    );

    // `promptConfig` now exists, so the client reads these instead of its
    // `true / false` fallback. Pin them so a flag-less regression can't
    // silently strip Read line numbers.
    assert!(metadata.enable_line_numbers);
    assert!(metadata.use_sparse_read_line_numbers);
    let loop_nudge = metadata
        .loop_nudge
        .expect("loop_nudge is set with the flag");
    assert_eq!(loop_nudge.min_repetitions, 2);
    assert_eq!(loop_nudge.min_message_length, 10);
    assert!(loop_nudge.inject_reminder);
}

/// End to end over the local stream: the plugin id the run was started
/// with wins over whatever display name the client puts in `RunRequest`.
#[tokio::test]
async fn a_run_ready_frame_names_the_plugin_id_the_run_serves() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let route = service
        .begin("display-name-run", &custom_run_message())
        .await
        .unwrap();
    let InferenceRoute::Local(run) = route else {
        panic!("plugin model must start a local run");
    };
    let (mut receiver, subscription) =
        service.subscribe("display-name-run".into(), Arc::clone(&run));
    run.append(
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conversation".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "Deepseek V4.1 Flash".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    let frame: pb::RunInferenceServerMessage =
        protocol::decode_unary(&receiver.recv().await.unwrap()).unwrap();
    let Some(pb::run_inference_server_message::Message::RunReady(ready)) = frame.message else {
        panic!("expected RunReady first");
    };
    assert_eq!(
        ready.resolved_model.map(|model| model.model_id),
        Some(SERVED_MODEL_ID.into())
    );
    assert_eq!(ready.self_summary_flavor.as_deref(), Some("generic"));
    assert!(ready.self_summary_include_transcript);
    drop(subscription);
}

#[tokio::test]
async fn official_models_create_cursor_official_call_records_excluded_from_overview() {
    let root = tempfile::tempdir().unwrap();
    let store = CallStore::at(root.path().join("calls.db"));
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        store.clone(),
    );
    let route = service
        .begin(
            "official-run",
            &pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "conversation".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: "gpt-5".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await
        .unwrap();
    assert!(matches!(route, InferenceRoute::Upstream));
    let snapshot = store.snapshot(200).await;
    assert_eq!(snapshot.calls.len(), 1);
    assert!(
        snapshot.calls[0]
            .call_id
            .starts_with("cursor:official-run:"),
        "expected unique cursor call_id for official-run, got {}",
        snapshot.calls[0].call_id
    );
    assert_eq!(snapshot.calls[0].run_id, "cursor-official");
    assert_eq!(snapshot.calls[0].provider_type, "cursor");
    assert_eq!(snapshot.calls[0].model_id, "gpt-5");
    assert_eq!(
        snapshot.calls[0].request_url,
        "https://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE",
        "official RunInferenceSSE call must record the SSE endpoint URL"
    );
    assert_eq!(snapshot.storage.call_count, 1);
    let overview = store.overview(None, None, &[], None).await;
    assert_eq!(overview.metrics.llm_calls, 0);
    assert_eq!(overview.metrics.running_calls, 0);
}

#[test]
fn output_retains_history_after_close_until_expire() {
    let output = OutputHub::new();
    output.emit(Bytes::from_static(b"first"));
    let mut receiver = output.subscribe();
    assert_eq!(receiver.try_recv().unwrap(), Bytes::from_static(b"first"));
    output.close();
    assert!(output.is_closed());
    assert!(output.has_history());
    assert!(receiver.try_recv().is_err());
    assert!(!output.emit(Bytes::from_static(b"late")));
    let mut late = output.subscribe();
    assert_eq!(late.try_recv().unwrap(), Bytes::from_static(b"first"));
    output.expire();
    assert!(!output.has_history());
}

#[tokio::test(start_paused = true)]
async fn idle_run_emits_server_heartbeats_without_polluting_replay_history() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let route = service
        .begin(
            "heartbeat-run",
            &pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "conversation".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: SERVED_MODEL_ID.into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await
        .unwrap();
    let InferenceRoute::Local(run) = route else {
        panic!("plugin model must start a local run");
    };
    let (mut receiver, subscription) = service.subscribe("heartbeat-run".into(), Arc::clone(&run));
    run.append(
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conversation".into(),
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    let first = receiver.recv().await.unwrap();
    let first_msg: pb::RunInferenceServerMessage = protocol::decode_unary(&first).unwrap();
    let Some(pb::run_inference_server_message::Message::RunReady(ready)) = first_msg.message else {
        panic!("expected RunReady first");
    };
    assert!(ready.accepts_client_heartbeat);
    assert!(ready.accepts_agent_events);

    tokio::time::sleep(SERVER_HEARTBEAT_INTERVAL).await;
    let second = receiver.recv().await.unwrap();
    let second_msg: pb::RunInferenceServerMessage = protocol::decode_unary(&second).unwrap();
    assert!(matches!(
        second_msg.message,
        Some(pb::run_inference_server_message::Message::Heartbeat(_))
    ));

    // Heartbeats must stay ephemeral so reconnecting clients only replay real frames.
    let (mut late_receiver, late_subscription) =
        service.subscribe("heartbeat-run".into(), Arc::clone(&run));
    let replayed = late_receiver.try_recv().unwrap();
    let replayed_msg: pb::RunInferenceServerMessage = protocol::decode_unary(&replayed).unwrap();
    assert!(matches!(
        replayed_msg.message,
        Some(pb::run_inference_server_message::Message::RunReady(_))
    ));
    assert!(late_receiver.try_recv().is_err());

    run.append(
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                pb::RunInferenceFinishRun {
                    aborted: false,
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    drop(late_subscription);
    drop(subscription);
}
/// Cursor decides replay from the per-part `is_already_summarized` flag, so a
/// streamed thinking block must carry it on every frame — a delta without it
/// reads as raw chain of thought even after its start said otherwise.
#[test]
fn thinking_frames_carry_the_blocks_summarized_flag() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut frames = Vec::new();
    let mut send = |frame: pb::InferenceStreamResponse| frames.push(frame);
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingDelta("why".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ThinkingSignature("sig".into()),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let thinking: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame.response.as_ref() {
            Some(pb::inference_stream_response::Response::ThinkingPart(part)) => Some(part),
            _ => None,
        })
        .collect();
    assert_eq!(
        thinking.len(),
        3,
        "start is a boundary marker and must not become an empty reasoning frame"
    );
    for part in thinking {
        assert_eq!(
            part.is_already_summarized,
            Some(true),
            "every content frame of a summarized block must say so"
        );
    }
}

/// A provider that streams raw chain of thought must not claim it is already
/// summarized: the client would then replay the signature instead of the text.
#[test]
fn raw_reasoning_is_not_marked_as_summarized() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut frames = Vec::new();
    let mut send = |frame: pb::InferenceStreamResponse| frames.push(frame);
    encoder.push(
        &ModelEvent::ThinkingStart { summarized: false },
        None,
        &mut send,
    );
    encoder.push(&ModelEvent::ThinkingDelta("raw".into()), None, &mut send);
    let summaries: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame.response.as_ref() {
            Some(pb::inference_stream_response::Response::ThinkingPart(part)) => {
                Some(part.is_already_summarized)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        summaries,
        vec![Some(false)],
        "a raw reasoning block must never claim to be summarized"
    );
}

/// A summarized block must not leak its flag into a later block or implicit
/// delta that arrives after `ThinkingEnd`.
#[test]
fn summarized_flag_does_not_leak_across_thinking_blocks() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut frames = Vec::new();
    let mut send = |frame: pb::InferenceStreamResponse| frames.push(frame);
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingDelta("first".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ThinkingDelta("implicit-raw".into()),
        ModelEvent::ThinkingEnd,
    ] {
        encoder.push(&event, None, &mut send);
    }
    let summaries: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame.response.as_ref() {
            Some(pb::inference_stream_response::Response::ThinkingPart(part)) => {
                Some(part.is_already_summarized)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        summaries,
        vec![Some(true), Some(true), Some(false), Some(false)]
    );
}

/// The canonical message is what the client keeps instead of its own stream
/// buffer: it must carry the reasoning part's signature and model name, which
/// is exactly what the buffer path needs to keep a summarized part at all.
#[test]
fn the_canonical_message_keeps_the_signed_reasoning_part() {
    let mut encoder = ResponseEncoder::new("custom:p/claude".into(), "msg_1".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingDelta("summary".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ThinkingSignature("sig".into()),
        ModelEvent::TextStart,
        ModelEvent::TextDelta("Hi".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(crate::provider::FinishReason::Stop),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("a turn with output is canonical");
    assert_eq!(info.model, "custom:p/claude");
    assert_eq!(info.supports_self_summary, Some(true));
    assert_eq!(info.messages.len(), 1);
    let assistant = &info.messages[0];
    assert_eq!(assistant.content.as_deref(), Some("Hi"));
    let part = assistant
        .reasoning_parts
        .first()
        .expect("reasoning must be kept");
    assert_eq!(part.text, "summary");
    assert_eq!(part.signature.as_deref(), Some("sig"));
    assert_eq!(part.model_name.as_deref(), Some("custom:p/claude"));
}

/// An invocation that produced nothing (including an empty thinking block with
/// no deltas or signature) sends no canonical message, and an incomplete turn
/// without `Done` sends none either.
#[test]
fn an_empty_or_incomplete_invocation_sends_no_canonical_message() {
    let mut empty = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingEnd,
        ModelEvent::Usage(crate::model::Usage {
            input_tokens: Some(7),
            ..Default::default()
        }),
        ModelEvent::Done(crate::provider::FinishReason::Stop),
    ] {
        empty.push(&event, None, &mut send);
    }
    assert!(empty.finish().is_none());

    let mut incomplete = ResponseEncoder::new("model".into(), "msg".into());
    incomplete.push(&ModelEvent::TextDelta("partial".into()), None, &mut send);
    assert!(incomplete.finish().is_none());
}

/// An empty thinking block before normal output must not leave an empty
/// reasoning part in `response_info`.
#[test]
fn empty_thinking_blocks_do_not_pollute_reasoning_parts() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("Hi".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(crate::provider::FinishReason::Stop),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("text output is canonical");
    assert!(
        info.messages[0].reasoning_parts.is_empty(),
        "text-only output carries no reasoning parts"
    );
}

/// A tool call's canonical form has to match the streamed arguments exactly:
/// an object or empty arguments become `Struct` args, and anything the model
/// emitted that is not an object is kept verbatim as raw text. Unclosed or
/// out-of-order calls still flush in index order so `response_info` never omits
/// a streamed tool call.
#[test]
fn canonical_tool_calls_keep_object_empty_and_raw_arguments_in_order() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ToolCallStart {
            index: 2,
            call_id: "call-2".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 2,
            delta: "not json".into(),
        },
        ModelEvent::ToolCallEnd { index: 2 },
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-0".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: r#"{"q":"a"}"#.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::ToolCallStart {
            index: 1,
            call_id: "call-1".into(),
            name: "ping".into(),
        },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("tool calls are output");
    let calls = &info.messages[0].tool_calls;
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].tool_call_id, "call-0");
    assert!(calls[0].args.is_some(), "an object becomes Struct args");
    assert!(calls[0].raw_tool_call_args.is_none());
    assert_eq!(calls[1].tool_call_id, "call-1");
    assert!(
        calls[1].args.is_some() && calls[1].raw_tool_call_args.is_none(),
        "empty arguments normalize to an empty Struct"
    );
    assert_eq!(calls[2].tool_call_id, "call-2");
    assert!(calls[2].args.is_none(), "non-object stays raw text");
    assert_eq!(calls[2].raw_tool_call_args.as_deref(), Some("not json"));
}

/// A signature that follows a redacted part belongs to its own block: writing it
/// onto the opaque part would make `is_redacted` a lie and replay the redacted
/// payload as if it were readable reasoning.
#[test]
fn a_signature_after_redacted_reasoning_opens_its_own_part() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::RedactedThinking("opaque".into()),
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingDelta("visible".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ThinkingSignature("sig".into()),
        ModelEvent::Done(crate::provider::FinishReason::Stop),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("reasoning is output");
    let parts = &info.messages[0].reasoning_parts;
    assert_eq!(parts.len(), 2, "redacted and signed blocks stay separate");
    assert!(parts[0].is_redacted);
    assert!(
        parts[0].signature.is_none(),
        "opaque part takes no signature"
    );
    assert_eq!(parts[1].text, "visible");
    assert_eq!(parts[1].signature.as_deref(), Some("sig"));
}

/// `OpenAI` Responses reasoning items carry `encrypted_content` via
/// `ProviderReplayState`, which must survive a full Cursor round-trip into the
/// next turn's Responses `input` without abusing Anthropic's `signature`.
#[test]
fn openai_responses_encrypted_reasoning_survives_two_turn_round_trip() {
    let mut encoder = ResponseEncoder::new("custom:p/gpt-5".into(), "msg_1".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    let reasoning_item = serde_json::json!({
        "type": "reasoning",
        "id": "rs_turn1",
        "summary": [{ "type": "summary_text", "text": "thinking summary" }],
        "encrypted_content": "gAAAAAB_encrypted_payload"
    });
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingDelta("thinking summary".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: r#"{"q":"weather"}"#.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::ProviderReplayState(crate::model::ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: serde_json::json!({ "items": [reasoning_item] }),
        }),
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }

    let info = encoder.finish().expect("turn 1 produces response_info");
    let response_msg = &info.messages[0];
    assert!(
        response_msg.reasoning_parts[0].signature.is_none(),
        "Responses encrypted_content must never be disguised as an Anthropic signature"
    );

    let turn2_request = pb::InferenceStreamRequest {
        messages: vec![
            pb::InferenceCoreMessage {
                role: 1,
                content: Some(pb::inference_core_message::Content::Text(
                    "check weather".into(),
                )),
                ..Default::default()
            },
            pb::InferenceCoreMessage {
                role: response_msg.role,
                content: response_msg
                    .content
                    .clone()
                    .map(pb::inference_core_message::Content::Text),
                tool_calls: response_msg.tool_calls.clone(),
                reasoning_parts: response_msg.reasoning_parts.clone(),
                assistant_part_order: response_msg.assistant_part_order.clone(),
                assistant_text_parts: response_msg.assistant_text_parts.clone(),
                anthropic_native_content: response_msg.anthropic_native_content.clone(),
                ..Default::default()
            },
            pb::InferenceCoreMessage {
                role: 3,
                content: Some(pb::inference_core_message::Content::ToolContent(
                    pb::InferenceToolResultContent {
                        parts: vec![pb::InferenceToolResultPart {
                            tool_call_id: "call_1".into(),
                            tool_name: "lookup".into(),
                            result: Some(prost_types::Value {
                                kind: Some(prost_types::value::Kind::StringValue("sunny".into())),
                            }),
                            ..Default::default()
                        }],
                    },
                )),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let (projected, _) = project::project(
        &turn2_request,
        "custom:p/gpt-5",
        Options::default(),
        "",
        SubagentMode::Sync,
    )
    .unwrap();
    let body = crate::providers::adapters::responses_body_for_test(
        "gpt-5",
        &ModelInvocation {
            call_id: "call_2".into(),
            run_id: "run_1".into(),
            conversation_id: "conv_1".into(),
            provider_call_index: 1,
            request: projected,
        },
    )
    .unwrap();
    let input = body["input"].as_array().expect("Responses input array");
    assert_eq!(input[1], reasoning_item);
    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[3]["type"], "function_call_output");
}

/// Interleaved text and tool calls must preserve their exact order via
/// `assistant_part_order` and `assistant_text_parts` alongside aggregated
/// `content`, while standard bucketed order keeps those fields empty.
#[test]
fn interleaved_output_preserves_part_order_and_text_segments() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::TextStart,
        ModelEvent::TextDelta("文字 A".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: r#"{"q":"x"}"#.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("文字 B".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("interleaved turn is canonical");
    let assistant = &info.messages[0];
    assert_eq!(assistant.content.as_deref(), Some("文字 A文字 B"));
    assert_eq!(
        assistant.assistant_part_order,
        vec![
            i32::from(pb::InferenceAssistantPartKind::Text),
            i32::from(pb::InferenceAssistantPartKind::ToolCall),
            i32::from(pb::InferenceAssistantPartKind::Text),
        ]
    );
    assert_eq!(assistant.assistant_text_parts, vec!["文字 A", "文字 B"]);

    let mut bucketed = ResponseEncoder::new("model".into(), "msg_2".into());
    for event in [
        ModelEvent::ThinkingStart { summarized: true },
        ModelEvent::ThinkingDelta("plan".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-2".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        bucketed.push(&event, None, &mut send);
    }
    let bucketed_info = bucketed.finish().expect("bucketed turn is canonical");
    let bucketed_assistant = &bucketed_info.messages[0];
    assert!(
        bucketed_assistant.assistant_part_order.is_empty(),
        "a bucketed turn has no assistant part order"
    );
    assert!(
        bucketed_assistant.assistant_text_parts.is_empty(),
        "a bucketed turn has no assistant text parts"
    );
}

fn reconstruct_assistant_parts(assistant: &pb::InferenceResponseMessage) -> Vec<(&str, &str)> {
    let text_parts = if assistant.assistant_text_parts.is_empty() {
        assistant.content.as_deref().into_iter().collect::<Vec<_>>()
    } else {
        assistant
            .assistant_text_parts
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    };
    let mut text_cursor = 0_usize;
    let mut tool_cursor = 0_usize;
    assistant
        .assistant_part_order
        .iter()
        .map(|&kind| {
            if kind == i32::from(pb::InferenceAssistantPartKind::Text) {
                let text = text_parts[text_cursor];
                text_cursor += 1;
                ("text", text)
            } else if kind == i32::from(pb::InferenceAssistantPartKind::ToolCall) {
                let call_id = assistant.tool_calls[tool_cursor].tool_call_id.as_str();
                tool_cursor += 1;
                ("tool", call_id)
            } else {
                panic!("unexpected part kind {kind}");
            }
        })
        .collect()
}

/// When explicit `assistant_part_order` is emitted across interleaved tool
/// calls (`Tool B (index 1)` -> `Text` -> `Tool A (index 0)`), `tool_calls`
/// must keep the exact slot order rather than re-sorting by `index`.
#[test]
fn interleaved_tool_calls_keep_slot_order_when_part_order_is_emitted() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ToolCallStart {
            index: 1,
            call_id: "call-B".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 1,
            delta: r#"{"q":"b"}"#.into(),
        },
        ModelEvent::ToolCallEnd { index: 1 },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("mid".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-A".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: r#"{"q":"a"}"#.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }

    let info = encoder.finish().expect("interleaved turn is canonical");
    assert_eq!(
        reconstruct_assistant_parts(&info.messages[0]),
        vec![("tool", "call-B"), ("text", "mid"), ("tool", "call-A")]
    );
}

/// A tool call that starts before text and finishes after it (such as `OpenAI`
/// Chat emitting `ToolCallEnd` at `finish()`) must keep its `ToolCallStart`
/// position before the text rather than moving after it.
#[test]
fn tool_call_spanning_text_keeps_start_position() {
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-A".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: r#"{"q":"a"}"#.into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("B".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }

    let info = encoder.finish().expect("interleaved turn is canonical");
    assert_eq!(
        reconstruct_assistant_parts(&info.messages[0]),
        vec![("tool", "call-A"), ("text", "B")]
    );
}

/// JSON objects with integers that lose precision in `f64` must stay in
/// `raw_tool_call_args` and replay back through `project` with exact values.
#[test]
fn large_integers_in_nested_tool_arguments_round_trip_without_f64_rounding() {
    let raw_args =
        r#"{"id":9007199254740993,"nested":{"ids":[-9007199254740993,9007199254740993]}}"#;
    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-big".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: raw_args.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("tool call is canonical");
    let call = &info.messages[0].tool_calls[0];
    assert!(call.args.is_none(), "lossy numbers must bypass Struct");
    assert_eq!(call.raw_tool_call_args.as_deref(), Some(raw_args));

    let next_turn = pb::InferenceStreamRequest {
        messages: vec![pb::InferenceCoreMessage {
            role: 2,
            tool_calls: info.messages[0].tool_calls.clone(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let (projected, _) = project::project(
        &next_turn,
        "model",
        Options::default(),
        "",
        SubagentMode::Sync,
    )
    .unwrap();
    let crate::model::ProjectedContent::Assistant { calls, .. } = &projected.history[0].content
    else {
        panic!("expected projected assistant message");
    };
    assert_eq!(
        calls[0].arguments["id"],
        serde_json::json!(9_007_199_254_740_993_u64)
    );
    assert_eq!(
        calls[0].arguments["nested"]["ids"][0],
        serde_json::json!(-9_007_199_254_740_993_i64)
    );
    assert_eq!(
        calls[0].arguments["nested"]["ids"][1],
        serde_json::json!(9_007_199_254_740_993_u64)
    );
}

/// Integers larger than `u64::MAX` already round to `f64` when deserialized to
/// `serde_json::Value`; raw-token validation must preserve `raw_tool_call_args`
/// verbatim and `project` + adapter replay must forward the exact text.
#[test]
fn u64_overflow_integers_in_tool_arguments_round_trip_verbatim() {
    let raw_args = r#"{"id":18446744073709551617}"#;
    let mut encoder = ResponseEncoder::new("custom:p/gpt-5".into(), "msg".into());
    let mut send = |_: pb::InferenceStreamResponse| {};
    for event in [
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_huge".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: raw_args.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }
    let info = encoder.finish().expect("tool call is canonical");
    let call = &info.messages[0].tool_calls[0];
    assert!(call.args.is_none());
    assert_eq!(call.raw_tool_call_args.as_deref(), Some(raw_args));

    let next_turn = pb::InferenceStreamRequest {
        messages: vec![pb::InferenceCoreMessage {
            role: 2,
            tool_calls: info.messages[0].tool_calls.clone(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let (projected, _) = project::project(
        &next_turn,
        "custom:p/gpt-5",
        Options::default(),
        "",
        SubagentMode::Sync,
    )
    .unwrap();
    let body = crate::providers::adapters::responses_body_for_test(
        "gpt-5",
        &ModelInvocation {
            call_id: "call_2".into(),
            run_id: "run_1".into(),
            conversation_id: "conv_1".into(),
            provider_call_index: 1,
            request: projected,
        },
    )
    .unwrap();
    assert_eq!(body["input"][0]["type"], "function_call");
    assert_eq!(body["input"][0]["arguments"], raw_args);
}

fn cancel_message(id: &str) -> pb::RunInferenceClientMessage {
    pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::CancelInvocation(
            pb::RunInferenceCancelInvocation {
                invocation_id: id.into(),
            },
        )),
    }
}

fn received_cancel_ids(mut receiver: mpsc::Receiver<pb::RunInferenceClientMessage>) -> Vec<String> {
    let mut ids = Vec::new();
    while let Ok(message) = receiver.try_recv() {
        if let Some(pb::run_inference_client_message::Message::CancelInvocation(cancel)) =
            message.message
        {
            ids.push(cancel.invocation_id);
        }
    }
    ids
}

#[tokio::test]
async fn append_reorders_out_of_order_frames_and_verifies_duplicate_payloads() {
    let (sender, receiver) = mpsc::channel(RUN_INPUT_QUEUE_FRAMES);
    let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conversation", SERVED_MODEL_ID));

    // Simulate `BidiBaseTransport`'s concurrent AppendWindow(32): seqno 4 arrives
    // ahead of 3, and 2 arrives before 1, plus identical retries and conflicting retries.
    run.append(0, cancel_message("m0")).await.unwrap();
    run.append(4, cancel_message("m4")).await.unwrap();
    run.append(4, cancel_message("m4")).await.unwrap();
    let pending_conflict = run
        .append(4, cancel_message("m4-conflict"))
        .await
        .expect_err("conflicting duplicate pending payload must fail");
    assert!(matches!(pending_conflict, Error::Protocol(_)));

    run.append(2, cancel_message("m2")).await.unwrap();
    run.append(1, cancel_message("m1")).await.unwrap();
    run.append(1, cancel_message("m1")).await.unwrap();
    let delivered_conflict = run
        .append(1, cancel_message("m1-conflict"))
        .await
        .expect_err("conflicting duplicate delivered payload must fail");
    assert!(matches!(delivered_conflict, Error::Protocol(_)));

    run.append(3, cancel_message("m3")).await.unwrap();

    assert_eq!(
        received_cancel_ids(receiver),
        vec!["m0", "m1", "m2", "m3", "m4"],
        "out-of-order frames must be delivered strictly by seqno"
    );
}

#[tokio::test]
async fn append_rejects_negative_or_unbounded_sequence_jumps() {
    let (sender, _receiver) = mpsc::channel(RUN_INPUT_QUEUE_FRAMES);
    let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conversation", SERVED_MODEL_ID));

    let neg = run
        .append(-1, cancel_message("neg"))
        .await
        .expect_err("negative seqno must fail");
    assert!(matches!(neg, Error::Protocol(_)), "unexpected error: {neg}");

    let too_far = run
        .append(MAX_APPEND_REORDER_WINDOW, cancel_message("far"))
        .await
        .expect_err("jump past reorder window must fail");
    assert!(
        matches!(too_far, Error::Protocol(_)),
        "unexpected error: {too_far}"
    );
}

#[tokio::test]
async fn append_succeeds_when_trailing_buffered_frame_cannot_deliver_after_close() {
    // Capacity 1 forces `drain_ready` on seqno 1 to block on `reserve()` until
    // the receiver consumes seqno 0 and drops the channel.
    let (sender, mut receiver) = mpsc::channel(1);
    let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conversation", SERVED_MODEL_ID));

    // Buffer seqno 1 ahead of seqno 0, then close the receiver as if `serve()`
    // processed seqno 0 (e.g. FinishRun) and exited before seqno 1 drained.
    run.append(1, cancel_message("trailing")).await.unwrap();
    run.append(3, cancel_message("also-trailing"))
        .await
        .unwrap();
    let deliver_seq0 = async { run.append(0, cancel_message("finish")).await };
    let close_after_seq0 = async {
        let first = receiver.recv().await.expect("seqno 0 arrives");
        assert!(
            matches!(
                first.message,
                Some(pb::run_inference_client_message::Message::CancelInvocation(c)) if c.invocation_id == "finish"
            ),
            "expected seqno 0 first"
        );
        drop(receiver);
    };
    let (res, ()) = tokio::join!(deliver_seq0, close_after_seq0);
    assert!(
        res.is_ok(),
        "seqno 0 succeeded even though trailing seqno 1 found the channel closed: {res:?}"
    );

    // Identical retries of already-acknowledged seqnos succeed after close.
    for (seqno, id) in [(0, "finish"), (1, "trailing"), (3, "also-trailing")] {
        run.append(seqno, cancel_message(id)).await.unwrap();
    }
    // Conflicting retry of an acked-at-close seqno must fail.
    assert!(matches!(
        run.append(3, cancel_message("conflict")).await,
        Err(Error::Protocol(_))
    ));
    let after_close = run
        .append(2, cancel_message("after-close"))
        .await
        .expect_err("new append after stream end must fail");
    assert!(
        matches!(after_close, Error::Protocol(_)),
        "unexpected error: {after_close}"
    );
    let retry_undelivered = run
        .append(2, cancel_message("after-close-retry"))
        .await
        .expect_err("retry of an undelivered seqno after stream end must still fail");
    assert!(
        matches!(retry_undelivered, Error::Protocol(_)),
        "unexpected error: {retry_undelivered}"
    );
}

#[tokio::test]
async fn finish_rejects_new_input_while_waiting_for_an_invocation() {
    let (sender, input) = mpsc::channel(1);
    let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conversation", SERVED_MODEL_ID));
    run.append(3, cancel_message("already-acked"))
        .await
        .unwrap();
    let (release, blocked) = tokio::sync::oneshot::channel::<()>();
    let mut tasks = JoinSet::new();
    tasks.spawn(async move { blocked.await.unwrap() });
    let state = LoopState {
        output: run.output_hub(),
        cancellation: run.cancellation(),
        invocations: Arc::default(),
        tasks,
        exit: Some(RunExit::Finished),
        provider_call_index: 0,
    };
    let weak = Arc::downgrade(&run);
    let mut finish = std::pin::pin!(state.finish(input, &weak));
    assert!(futures_util::poll!(&mut finish).is_pending());
    assert!(run.input.is_closed());
    assert!(run.append(0, cancel_message("late")).await.is_err());
    run.append(3, cancel_message("already-acked"))
        .await
        .unwrap();
    assert!(run.append(3, cancel_message("different")).await.is_err());
    release.send(()).unwrap();
    let _ = finish.await;
}

#[tokio::test]
async fn append_drains_acked_frames_after_gap_filler_is_cancelled() {
    let (sender, mut receiver) = mpsc::channel(1);
    let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conversation", SERVED_MODEL_ID));

    run.append(0, cancel_message("m0")).await.unwrap();
    let first = receiver.recv().await.expect("seqno 0 arrives");
    assert!(
        matches!(
            first.message,
            Some(pb::run_inference_client_message::Message::CancelInvocation(c)) if c.invocation_id == "m0"
        ),
        "expected m0"
    );

    // Frame 2 is acknowledged and buffered ahead of frame 1.
    run.append(2, cancel_message("m2")).await.unwrap();

    // Frame 1 fills the 1-slot channel and then blocks in `drain_ready` waiting
    // to reserve capacity for frame 2. Cancelling that request must not drop
    // frame 2: the Run continues draining once the consumer makes space.
    {
        let mut append1 = std::pin::pin!(run.append(1, cancel_message("m1")));
        tokio::select! {
            biased;
            res = &mut append1 => panic!("expected frame 1 drain to block on full channel: {res:?}"),
            () = tokio::task::yield_now() => {}
        }
    }

    let second = receiver.recv().await.expect("seqno 1 arrives");
    assert!(
        matches!(
            second.message,
            Some(pb::run_inference_client_message::Message::CancelInvocation(c)) if c.invocation_id == "m1"
        ),
        "expected m1"
    );

    let third = receiver
        .recv()
        .await
        .expect("seqno 2 arrives without another append");
    assert!(
        matches!(
            third.message,
            Some(pb::run_inference_client_message::Message::CancelInvocation(c)) if c.invocation_id == "m2"
        ),
        "expected m2"
    );

    run.append(1, cancel_message("m1")).await.unwrap();
    assert!(
        receiver.try_recv().is_err(),
        "frame 2 must be delivered at most once"
    );
}

#[test]
fn empty_deltas_never_emit_wire_frames_or_split_thinking() {
    use pb::inference_stream_response::Response;

    let mut encoder = ResponseEncoder::new("model".into(), "msg".into());
    let mut frames = Vec::new();
    let mut send = |frame: pb::InferenceStreamResponse| {
        if let Some(response) = frame.response {
            frames.push(response);
        }
    };
    for event in [
        ModelEvent::ThinkingStart { summarized: false },
        ModelEvent::ThinkingDelta("first".into()),
        ModelEvent::ThinkingDelta(String::new()),
        ModelEvent::TextDelta(String::new()),
        ModelEvent::ThinkingDelta(" second".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("Hello".into()),
        ModelEvent::TextDelta(String::new()),
        ModelEvent::TextEnd,
        ModelEvent::Done(crate::provider::FinishReason::Stop),
    ] {
        encoder.push(&event, None, &mut send);
    }

    assert!(
        !frames.iter().any(|response| matches!(
            response,
            Response::TextPart(part) if part.text.is_empty() && !part.is_final
        )),
        "empty TextDelta must not emit an empty non-final text_part frame"
    );
    assert!(
        !frames.iter().any(|response| matches!(
            response,
            Response::ThinkingPart(part) if part.text.is_empty() && !part.is_final
        )),
        "empty ThinkingDelta must not emit an empty non-final thinking_part frame"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|response| matches!(
                response,
                Response::ThinkingPart(part) if part.is_final
            ))
            .count(),
        1,
        "empty TextDelta during open thinking must not close or split the thinking block"
    );

    let info = encoder.finish().expect("turn produces response_info");
    let parts = &info.messages[0].reasoning_parts;
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].text, "first second");
    assert_eq!(info.messages[0].content.as_deref(), Some("Hello"));
}

#[test]
fn prompt_model_metadata_advertises_smart_mode_classifier_only_when_active() {
    let local = LocalModel {
        display_name: "GPT-5".into(),
        model_id: "gpt-5".into(),
        provider_type: "openai".into(),
    };
    let ask_question = AskQuestionSettings::default();
    let mut setup = run_setup(Some(&local), &[], &ask_question);
    let disabled = setup.prompt_model_metadata(&pb::RunInferenceRunRequest::default(), None);
    assert_eq!(disabled.smart_mode_classifier_mode, None);
    assert_eq!(disabled.smart_mode_classifier_shadow_mode, None);
    assert_eq!(disabled.smart_mode_classifier_invoked_files, None);

    setup.auto_review_active = true;
    let enabled = setup.prompt_model_metadata(&pb::RunInferenceRunRequest::default(), None);
    assert_eq!(enabled.smart_mode_classifier_mode, Some(true));
    assert_eq!(enabled.smart_mode_classifier_shadow_mode, Some(false));
    assert_eq!(enabled.smart_mode_classifier_invoked_files, Some(true));
}

#[test]
fn parallel_tool_calls_serialize_non_overlapping_wire_frames() {
    use pb::inference_stream_response::Response;

    let mut encoder = ResponseEncoder::new("deepseek".into(), "msg-parallel".into());
    let mut parts = Vec::new();
    let mut send = |frame: pb::InferenceStreamResponse| {
        if let Some(Response::ToolCallPart(part)) = frame.response {
            parts.push((
                part.tool_call_id,
                part.tool_name,
                part.args,
                part.is_complete,
            ));
        }
    };

    // OpenAI Chat streams tool 0, then tool 1, then ends both at `finish()`.
    for event in [
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_0".into(),
            name: "Shell".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"cmd\":\"ls\"}".into(),
        },
        ModelEvent::ToolCallStart {
            index: 1,
            call_id: "call_1".into(),
            name: "Shell".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 1,
            delta: "{\"cmd\":\"pwd\"}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::ToolCallEnd { index: 1 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }

    assert_eq!(
        parts,
        vec![
            ("call_0".into(), "Shell".into(), String::new(), false),
            (
                "call_0".into(),
                String::new(),
                "{\"cmd\":\"ls\"}".into(),
                false
            ),
            (
                "call_0".into(),
                "Shell".into(),
                "{\"cmd\":\"ls\"}".into(),
                true
            ),
            ("call_1".into(), "Shell".into(), String::new(), false),
            (
                "call_1".into(),
                String::new(),
                "{\"cmd\":\"pwd\"}".into(),
                false
            ),
            (
                "call_1".into(),
                "Shell".into(),
                "{\"cmd\":\"pwd\"}".into(),
                true
            ),
        ]
    );
    let info = encoder.finish().expect("turn produces response_info");
    assert_eq!(info.messages[0].tool_calls.len(), 2);
    assert_eq!(info.messages[0].tool_calls[0].tool_call_id, "call_0");
    assert_eq!(info.messages[0].tool_calls[1].tool_call_id, "call_1");
}

#[test]
fn interleaved_parallel_tool_calls_keep_deltas_contiguous_on_wire() {
    use pb::inference_stream_response::Response;

    let mut encoder = ResponseEncoder::new("deepseek".into(), "msg-interleaved".into());
    let mut parts = Vec::new();
    let mut send = |frame: pb::InferenceStreamResponse| {
        if let Some(Response::ToolCallPart(part)) = frame.response {
            parts.push((
                part.tool_call_id,
                part.tool_name,
                part.args,
                part.is_complete,
            ));
        }
    };

    // Tool 1 starts and ends before tool 0 finishes receiving its second delta.
    for event in [
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_0".into(),
            name: "Shell".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"cmd\":".into(),
        },
        ModelEvent::ToolCallStart {
            index: 1,
            call_id: "call_1".into(),
            name: "Read".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 1,
            delta: "{\"path\":\"a\"}".into(),
        },
        ModelEvent::ToolCallEnd { index: 1 },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "\"ls\"}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(crate::provider::FinishReason::ToolUse),
    ] {
        encoder.push(&event, None, &mut send);
    }

    assert_eq!(
        parts,
        vec![
            ("call_0".into(), "Shell".into(), String::new(), false),
            ("call_0".into(), String::new(), "{\"cmd\":".into(), false),
            ("call_0".into(), String::new(), "\"ls\"}".into(), false),
            (
                "call_0".into(),
                "Shell".into(),
                "{\"cmd\":\"ls\"}".into(),
                true
            ),
            (
                "call_1".into(),
                "Read".into(),
                "{\"path\":\"a\"}".into(),
                true
            ),
        ]
    );
    let info = encoder.finish().expect("turn produces response_info");
    assert_eq!(info.messages[0].tool_calls.len(), 2);
    assert_eq!(info.messages[0].tool_calls[0].tool_call_id, "call_0");
    assert_eq!(info.messages[0].tool_calls[1].tool_call_id, "call_1");
}

#[tokio::test(start_paused = true)]
async fn missing_append_sequence_times_out_instead_of_hanging_forever() {
    use crate::loop_service::connect_frames::{END_STREAM_FLAG, EndStream, decode_end_stream};

    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let start = custom_run_message();
    let InferenceRoute::Local(run) = service.begin("gap-run", &start).await.unwrap() else {
        panic!("expected local run");
    };
    let (mut rx, _sub) = service.subscribe("gap-run".into(), Arc::clone(&run));
    run.append(0, start).await.unwrap();
    let _ready = rx.recv().await.expect("RunReady arrives");

    // Skip seqno 1 and send seqno 2 so a gap opens at seqno 1.
    run.append(2, cancel_message("after-gap")).await.unwrap();

    // Advance past APPEND_GAP_TIMEOUT (30s): the run must terminate with a
    // Connect `invalid_argument` end-stream error instead of emitting heartbeats forever.
    tokio::time::advance(APPEND_GAP_TIMEOUT + Duration::from_secs(1)).await;

    let mut terminal_error = None;
    while let Some(frame) = rx.recv().await {
        if frame.len() >= 5 && frame[0] & END_STREAM_FLAG != 0 {
            terminal_error = Some(decode_end_stream(&frame[5..]).unwrap());
            break;
        }
    }
    assert!(
        matches!(
            terminal_error,
            Some(EndStream::Error { ref code, .. }) if code == "invalid_argument"
        ),
        "expected invalid_argument end-stream on gap timeout, got {terminal_error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn begin_failure_wakes_waiting_sse_reader_immediately() {
    let root = tempfile::tempdir().unwrap();
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let empty_err = service
        .wait_route("")
        .await
        .expect_err("empty request_id must fail immediately");
    assert!(matches!(empty_err, Error::Protocol(_)));

    let waiter = {
        let svc = service.clone();
        tokio::spawn(async move { svc.wait_route("bad-handshake").await })
    };
    tokio::task::yield_now().await;

    // Start fails because conversation_id is missing; waiter must NOT hang 30s.
    let invalid = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: String::new(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: SERVED_MODEL_ID.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    let begin_err = service.begin("bad-handshake", &invalid).await.unwrap_err();
    assert!(matches!(begin_err, Error::Protocol(_)));

    // Resolve without advancing virtual clock at all!
    let wait_err = waiter
        .await
        .unwrap()
        .expect_err("wait_route must fail immediately");
    assert!(
        matches!(wait_err, Error::Protocol(ref msg) if msg.contains("conversation ID")),
        "unexpected wait_route error: {wait_err}"
    );
}

#[tokio::test]
async fn official_catalog_protects_official_slugs_from_byok_display_name_hijack() {
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "acme",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-secret-9999"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "my-sonnet".into(),
                display_name: "claude-4.5-sonnet".into(),
                ..Default::default()
            }],
        )
        .unwrap();
    let official_catalog = OfficialCatalog::new();
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_static("Bearer real-token"),
    );
    let token = OfficialCatalog::token_key(&headers);
    official_catalog.remember_available_models(
        token,
        vec![OfficialSlug {
            slug: "claude-4.5-sonnet".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: Vec::new(),
        }],
    );

    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    )
    .with_official_catalog(official_catalog);

    // Official slug must route Upstream instead of being hijacked by the BYOK model
    // whose display_name happens to match.
    let official_start = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "conv".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: "claude-4.5-sonnet".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    let route = service
        .begin_with_headers("official-slug-run", &official_start, &headers)
        .await
        .unwrap();
    assert!(matches!(route, InferenceRoute::Upstream));
}

async fn start_and_read_resolved_model(
    service: &InferenceService,
    request_id: &str,
    start: &pb::RunInferenceClientMessage,
    headers: &HeaderMap,
) -> Option<String> {
    let InferenceRoute::Local(run) = service
        .begin_with_headers(request_id, start, headers)
        .await
        .unwrap()
    else {
        panic!("expected local route for {request_id}");
    };
    let (mut rx, _sub) = service.subscribe(request_id.into(), Arc::clone(&run));
    run.append(0, start.clone()).await.unwrap();
    let frame = rx.recv().await.expect("RunReady must arrive");
    let msg = pb::RunInferenceServerMessage::decode(&frame[5..]).unwrap();
    let Some(pb::run_inference_server_message::Message::RunReady(ready)) = msg.message else {
        panic!("expected RunReady, got {msg:?}");
    };
    ready.resolved_model.map(|model| model.model_id)
}

fn run_start_message(conversation_id: &str, model_id: &str) -> pb::RunInferenceClientMessage {
    pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: conversation_id.into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: model_id.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    }
}

#[tokio::test]
async fn default_model_id_resolves_to_configured_default_byok_model() {
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "acme",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-secret-9999"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![
                crate::providers::AddModelInput {
                    id: "first-model".into(),
                    display_name: "First Model".into(),
                    ..Default::default()
                },
                crate::providers::AddModelInput {
                    id: "preferred-model".into(),
                    display_name: "Preferred Model".into(),
                    ..Default::default()
                },
            ],
        )
        .unwrap();
    let preferred_id = format!("custom:{pid}/preferred-model");
    let (default_tx, default_rx) = watch::channel(Some(preferred_id.clone()));
    let (hide_official_tx, hide_official_rx) = watch::channel(false);

    let mut real_headers = HeaderMap::new();
    real_headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_static("Bearer real-token"),
    );
    let mut local_headers = HeaderMap::new();
    local_headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_str(&crate::backend::local_cursor_authorization_for_test())
            .unwrap(),
    );

    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    )
    .with_default_model(default_rx)
    .with_hide_official_models(hide_official_rx);

    assert!(!service.is_local_model("default", &real_headers).unwrap());

    let default_start = run_start_message("conv-default", "default");

    // Real account with official models visible: Cursor Auto (`"default"`) goes upstream.
    let official_auto = service
        .begin_with_headers("default-run-official-auto", &default_start, &real_headers)
        .await
        .unwrap();
    assert!(matches!(official_auto, InferenceRoute::Upstream));

    // Local-only token always resolves `"default"` to the configured default BYOK model.
    assert_eq!(
        start_and_read_resolved_model(
            &service,
            "default-run-local",
            &default_start,
            &local_headers
        )
        .await
        .as_deref(),
        Some(preferred_id.as_str())
    );

    // When official models are hidden, `"default"` resolves to the preferred BYOK model.
    hide_official_tx.send(true).unwrap();
    assert_eq!(
        start_and_read_resolved_model(&service, "default-run-pref", &default_start, &real_headers)
            .await
            .as_deref(),
        Some(preferred_id.as_str())
    );

    // Clearing the explicit default falls back to the first configured model.
    default_tx.send(None).unwrap();
    assert_eq!(
        start_and_read_resolved_model(&service, "default-run-first", &default_start, &real_headers)
            .await
            .as_deref(),
        Some(format!("custom:{pid}/first-model").as_str())
    );

    // Explicit official models still route upstream.
    let official_start = run_start_message("conv-official", "claude-4.5-sonnet");
    let upstream = service
        .begin_with_headers("official-still-upstream", &official_start, &real_headers)
        .await
        .unwrap();
    assert!(matches!(upstream, InferenceRoute::Upstream));
}

#[tokio::test]
async fn default_model_id_routes_upstream_when_no_local_models_configured() {
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_static("Bearer real-token"),
    );

    assert!(!service.is_local_model("default", &headers).unwrap());
    let default_start = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "conv-empty".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: "default".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    let route = service
        .begin_with_headers("default-empty-upstream", &default_start, &headers)
        .await
        .unwrap();
    assert!(matches!(route, InferenceRoute::Upstream));
}

#[tokio::test]
async fn default_model_is_not_hijacked_by_byok_display_name_when_official_visible() {
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "acme",
            "https://acme.test/v1",
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-secret-9999"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "my-default-named".into(),
                display_name: "default".into(),
                ..Default::default()
            }],
        )
        .unwrap();

    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        CallStore::at(root.path().join("calls.db")),
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_static("Bearer real-token"),
    );

    assert!(
        !service.is_local_model("default", &headers).unwrap(),
        "BYOK display name \"default\" must not hijack Cursor Auto in is_local_model"
    );
    let route = service
        .begin_with_headers(
            "default-no-hijack",
            &run_start_message("conv-default-auto", "default"),
            &headers,
        )
        .await
        .unwrap();
    assert!(
        matches!(route, InferenceRoute::Upstream),
        "\"default\" must route Upstream when hide_official_models is false"
    );
}

#[test]
fn official_request_url_validates_https_cursor_host_and_uses_sse_path() {
    let make_headers = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            harness::UPSTREAM_URL_HEADER,
            axum::http::HeaderValue::from_str(value).unwrap(),
        );
        headers
    };

    assert_eq!(
        official_request_url(&HeaderMap::new(), OFFICIAL_RUN_INFERENCE_SSE_PATH),
        "https://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE",
        "missing header uses default Cursor origin"
    );
    assert_eq!(
        official_request_url(
            &make_headers("https://us-east.api2.cursor.sh/aiserver.v1.BidiService/BidiAppend"),
            OFFICIAL_RUN_INFERENCE_SSE_PATH,
        ),
        "https://us-east.api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE",
        "valid Cursor HTTPS host preserves host and records SSE path instead of BidiAppend"
    );
    assert_eq!(
        official_request_url(
            &make_headers("https://api2.cursor.sh:8443/aiserver.v1.BidiService/BidiAppend"),
            OFFICIAL_AGENT_RUN_SSE_PATH,
        ),
        "https://api2.cursor.sh:8443/agent.v1.AgentService/RunSSE",
        "explicit port on valid Cursor HTTPS host is preserved"
    );
    assert_eq!(
        official_request_url(
            &make_headers("http://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend"),
            OFFICIAL_RUN_INFERENCE_SSE_PATH,
        ),
        "https://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE",
        "non-HTTPS scheme must fall back to default Cursor URL"
    );
    assert_eq!(
        official_request_url(
            &make_headers("https://evil.example.com/aiserver.v1.BidiService/BidiAppend"),
            OFFICIAL_RUN_INFERENCE_SSE_PATH,
        ),
        "https://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE",
        "non-Cursor host must fall back to default Cursor URL"
    );
}

#[tokio::test]
async fn unclaimed_official_call_cancels_on_finish_without_cancelling_claimed_sse() {
    let root = tempfile::tempdir().unwrap();
    let store = CallStore::at(root.path().join("calls.db"));
    let service = InferenceService::new(
        ProviderStore::at(root.path().join("providers.json")).unwrap(),
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        store.clone(),
    );

    // 1. Unclaimed entry cancelled when finish() removes it.
    let unclaimed_route = service
        .begin("unclaimed-req", &run_start_message("conv-1", "gpt-5"))
        .await
        .unwrap();
    assert!(
        matches!(unclaimed_route, InferenceRoute::Upstream),
        "official model must route upstream"
    );
    service.finish("unclaimed-req");

    // 2. Claimed entry is NOT cancelled by finish() while subscription still holds guard.
    let claimed_route = service
        .begin("claimed-req", &run_start_message("conv-2", "gpt-5"))
        .await
        .unwrap();
    assert!(
        matches!(claimed_route, InferenceRoute::Upstream),
        "claimed official model must route upstream"
    );
    let mut sub = service.subscribe_upstream("claimed-req".into());
    let (recorder, cancel) = sub.take_recorder();
    let recorder = recorder.expect("claimed recorder present");
    let cancel = cancel.expect("claimed cancel guard present");
    service.finish("claimed-req");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !recorder.is_finished(),
        "finish() must not cancel an already-claimed upstream SSE call"
    );
    recorder.completed(FinishReason::Stop).await;
    drop(cancel);
    drop(sub);

    // 3. Reusing the same request_id allocates a distinct unique call_id without collision.
    let retry_route = service
        .begin("unclaimed-req", &run_start_message("conv-3", "gpt-5"))
        .await
        .unwrap();
    assert!(
        matches!(retry_route, InferenceRoute::Upstream),
        "reused request_id must route upstream"
    );
    service.finish("unclaimed-req");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let rows = store.llm_calls(20).await.unwrap();
        let unclaimed_cancelled = rows
            .iter()
            .filter(|row| {
                row.call_id.starts_with("cursor:unclaimed-req:")
                    && row.status == crate::calls::CallStatus::Cancelled
            })
            .count();
        if unclaimed_cancelled == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "both unclaimed official calls must transition to cancelled"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let rows = store.llm_calls(20).await.unwrap();
    let claimed = rows
        .iter()
        .find(|row| row.call_id.starts_with("cursor:claimed-req:"))
        .expect("claimed row exists");
    assert_eq!(
        claimed.status,
        crate::calls::CallStatus::Completed,
        "claimed call must finish completed"
    );
}
