use super::*;

fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("providers.json")).unwrap();
    (dir, store)
}

#[test]
fn builtin_local_magpie_defaults_off_and_keeps_its_saved_switch() {
    let (dir, store) = temp_store();
    let store = store.with_local_magpie();
    let snapshot = store.snapshot();
    assert_eq!(snapshot.providers.len(), 1);
    assert_eq!(snapshot.providers[0].id, LOCAL_MAGPIE_PROVIDER_ID);
    assert!(!snapshot.providers[0].enabled);

    store
        .set_provider_enabled(LOCAL_MAGPIE_PROVIDER_ID, Toggle::Enabled)
        .unwrap();
    let reopened = Store::open(dir.path().join("providers.json"))
        .unwrap()
        .with_local_magpie();
    let snapshot = reopened.snapshot();
    assert_eq!(snapshot.providers.len(), 1);
    assert!(snapshot.providers[0].enabled);
}

#[test]
fn gemini_protocol_round_trips_through_provider_storage() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "google",
            "https://generativelanguage.googleapis.com/v1beta",
            ProtocolKind::Gemini,
            Some("main"),
            Some("test-key"),
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "gemini-3-pro".into(),
                ..AddModelInput::default()
            }],
        )
        .unwrap();
    let full_id = custom_model_id(&id, "gemini-3-pro");
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let target = reopened.resolve_call(&full_id).unwrap();
    assert_eq!(target.protocol, ProtocolKind::Gemini);
    assert_eq!(target.upstream_model_id, "gemini-3-pro");
}

#[test]
fn masks_secrets_and_redacts_debug() {
    assert_eq!(mask_secret("sk-1234567890abcd"), "sk-1…abcd");
    assert_eq!(mask_secret("short"), "••••");
    assert_eq!(mask_secret("12345678"), "••••");
    let record = ProviderKeyRecord {
        id: "k1".into(),
        label: "main".into(),
        secret: "sk-super-secret-value".into(),
        enabled: true,
        models: None,
    };
    let formatted = format!("{record:?}");
    assert!(!formatted.contains("sk-super-secret-value"));
    assert!(formatted.contains("[REDACTED]"));
}

#[test]
fn normalizes_and_validates_base_urls() {
    assert_eq!(
        normalize_base_url(" https://api.openai.com/v1/ ").unwrap(),
        "https://api.openai.com/v1"
    );
    assert_eq!(host_label("https://acme.test/v1"), "acme.test");
    assert_eq!(host_label("http://127.0.0.1:3425"), "127.0.0.1:3425");
    assert!(normalize_base_url("ftp://example.com").is_err());
    assert!(normalize_base_url("https://user:pass@example.com").is_err());
    assert!(normalize_base_url("not-a-url").is_err());
}

#[test]
fn persists_round_trips_and_rotates_enabled_keys() {
    let (dir, store) = temp_store();
    let (id, snap) = store
        .create_provider(
            "acme-openai",
            "https://acme.test/v1/",
            ProtocolKind::OpenAiChat,
            Some("主密钥"),
            Some("sk-first-key-1111"),
        )
        .unwrap();
    assert_eq!(snap.providers.len(), 1);
    assert_eq!(snap.providers[0].base_url, "https://acme.test/v1");
    assert_eq!(snap.providers[0].keys[0].masked_secret, "sk-f…1111");

    let snap = store
        .add_key(&id, "备用密钥", "sk-second-key-2222")
        .unwrap();
    let first_key_id = snap.providers[0].keys[0].id.clone();

    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: Some(ProtocolKind::OpenAiResponses),
                images: true,
                max_output_tokens: Some(16_384),
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let full_id = custom_model_id(&id, "gpt-5");
    let first = store.resolve_call(&full_id).unwrap();
    let second = store.resolve_call(&full_id).unwrap();
    let third = store.resolve_call(&full_id).unwrap();
    assert_eq!(first.secret, "sk-first-key-1111");
    assert_eq!(second.secret, "sk-second-key-2222");
    assert_eq!(third.secret, "sk-first-key-1111");
    assert_eq!(first.protocol, ProtocolKind::OpenAiResponses);

    store
        .set_key_enabled(&id, &first_key_id, Toggle::Disabled)
        .unwrap();
    let fourth = store.resolve_call(&full_id).unwrap();
    assert_eq!(fourth.secret, "sk-second-key-2222");

    // Re-open from disk and check mode + catalog filtering.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.path().join("providers.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let catalog = reopened.configured_models();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id, full_id);
    assert_eq!(catalog[0].display_name, "GPT-5");
}

#[test]
fn hides_models_when_provider_disabled_or_without_enabled_keys() {
    let (_dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "no-key",
            "https://example.com",
            ProtocolKind::Anthropic,
            None,
            None,
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "claude-sonnet-4-5".into(),
                display_name: "Sonnet 4.5".into(),
                protocol: None,
                images: true,
                max_output_tokens: None,
                ..AddModelInput::default()
            }],
        )
        .unwrap();
    assert!(
        store.configured_models().is_empty(),
        "a provider with no enabled models configures none"
    );
    assert!(
        store
            .resolve_call(&custom_model_id(&id, "claude-sonnet-4-5"))
            .is_err()
    );

    let snap = store.add_key(&id, "k1", "sk-ant-1234567890").unwrap();
    assert_eq!(store.configured_models().len(), 1);
    assert_eq!(snap.providers[0].keys.len(), 1);

    store.set_provider_enabled(&id, Toggle::Disabled).unwrap();
    assert!(
        store.configured_models().is_empty(),
        "a disabled provider configures no models"
    );
}

fn update(model_id: &str) -> ModelUpdate {
    ModelUpdate {
        model_id: model_id.into(),
        display_name: model_id.into(),
        protocol: None,
        images: false,
        max_output_tokens: None,
        context_window: None,
        price: None,
        efforts: None,
        default_context: None,
        default_effort: None,
        fast: true,
        default_fast: false,
        call_id_policy: CallIdPolicy::default(),
        system_prompt: None,
        headers: Vec::new(),
        extra_params: None,
    }
}

#[test]
fn persists_extended_model_fields_into_catalog_and_calls() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "extended",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    store.add_key(&id, "k1", "sk-1234567890").unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                images: true,
                max_output_tokens: Some(8192),
                context_window: Some(1_000_000),
                price: Some(ModelPrice {
                    input: 2.5,
                    output: 10.0,
                    cache_read: 0.5,
                    cache_write: 3.0,
                    cache_write_1h: Some(4.0),
                    tiers: vec![ModelPriceTier {
                        above: 400_000,
                        input: 5.0,
                        output: 20.0,
                        cache_read: 1.0,
                        cache_write: 6.0,
                    }],
                }),
                efforts: Some(vec!["high".into(), "low".into(), "high".into()]),
                fast: false,
                call_id_policy: CallIdPolicy::Truncate64,
                system_prompt: Some("  Be terse.  ".into()),
                headers: vec![ModelHeader {
                    name: "X-Trace".into(),
                    value: "on".into(),
                }],
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let snapshot = store.snapshot();
    let model = &snapshot.providers[0].models[0];
    assert_eq!(model.context_window, Some(1_000_000));
    assert_eq!(model.efforts, Some(vec!["low".into(), "high".into()]));
    assert!(!model.fast);
    assert_eq!(model.call_id_policy, CallIdPolicy::Truncate64);
    assert_eq!(model.system_prompt.as_deref(), Some("Be terse."));
    assert_eq!(
        model.headers,
        vec![ModelHeader {
            name: "x-trace".into(),
            value: "on".into(),
        }]
    );
    assert_eq!(model.price.as_ref().unwrap().cache_write_1h, Some(4.0));

    let full_id = custom_model_id(&id, "gpt-5");
    let catalog = store.configured_models();
    assert_eq!(catalog[0].context_window, Some(1_000_000));
    assert_eq!(catalog[0].efforts, Some(vec!["low".into(), "high".into()]));
    assert!(!catalog[0].fast);

    let target = store.resolve_call(&full_id).unwrap();
    assert_eq!(target.call_id_policy, CallIdPolicy::Truncate64);
    assert_eq!(target.context_window, Some(1_000_000));
    assert_eq!(target.system_prompt.as_deref(), Some("Be terse."));
    assert_eq!(target.headers[0].name, "x-trace");

    // The price survives a restart for the call log's estimate.
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let price = reopened.price(&full_id).unwrap();
    assert!((price.output - 10.0).abs() < 1e-9);
    assert_eq!(price.tiers[0].above, 400_000);
    assert!((price.cost_usd(500_000, 1_000, 0, 0) - 2.52).abs() < 1e-9);
}

#[test]
fn update_models_writes_every_draft_or_none() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "atomic",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    store.add_key(&id, "k1", "sk-1234567890").unwrap();
    store
        .add_models(
            &id,
            vec![
                AddModelInput {
                    id: "a".into(),
                    display_name: "A".into(),
                    ..AddModelInput::default()
                },
                AddModelInput {
                    id: "b".into(),
                    display_name: "B".into(),
                    ..AddModelInput::default()
                },
            ],
        )
        .unwrap();

    let mut renamed = update("a");
    renamed.display_name = "A renamed".into();
    let mut broken = update("b");
    broken.headers = vec![ModelHeader {
        name: "bad header".into(),
        value: "on".into(),
    }];
    assert!(
        store
            .update_models(&id, vec![renamed.clone(), broken])
            .is_err()
    );
    assert_eq!(store.snapshot().providers[0].models[0].display_name, "A");

    assert!(
        store
            .update_models(&id, vec![update("a"), update("a")])
            .is_err()
    );

    let mut staged = update("b");
    staged.images = true;
    staged.call_id_policy = CallIdPolicy::Truncate64;
    staged.context_window = Some(200_000);
    store.update_models(&id, vec![renamed, staged]).unwrap();
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let models = &reopened.snapshot().providers[0].models;
    assert_eq!(models[0].display_name, "A renamed");
    assert_eq!(models[0].call_id_policy, CallIdPolicy::Preserve);
    assert!(models[1].images);
    assert_eq!(models[1].call_id_policy, CallIdPolicy::Truncate64);
    assert_eq!(models[1].context_window, Some(200_000));
    assert_eq!(
        reopened
            .resolve_call(&custom_model_id(&id, "a"))
            .unwrap()
            .call_id_policy,
        CallIdPolicy::Preserve
    );
    assert_eq!(
        reopened
            .resolve_call(&custom_model_id(&id, "b"))
            .unwrap()
            .call_id_policy,
        CallIdPolicy::Truncate64
    );
}

#[test]
fn model_test_target_ignores_disabled_flags_but_needs_a_key() {
    let (_dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "tested",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "m".into(),
                protocol: Some(ProtocolKind::Anthropic),
                ..AddModelInput::default()
            }],
        )
        .unwrap();
    assert!(store.resolve_test(&id, "m").is_err());

    store.add_key(&id, "k1", "sk-1234567890").unwrap();
    store.set_provider_enabled(&id, Toggle::Disabled).unwrap();
    store.set_model_enabled(&id, "m", Toggle::Disabled).unwrap();
    let target = store.resolve_test(&id, "m").unwrap();
    assert_eq!(target.protocol, ProtocolKind::Anthropic);
    assert_eq!(target.upstream_model_id, "m");
}

#[test]
fn set_models_enabled_writes_the_whole_group_or_none() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "grouped",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    store.add_key(&id, "k1", "sk-1234567890").unwrap();
    store
        .add_models(
            &id,
            vec![
                AddModelInput {
                    id: "g1/a".into(),
                    ..AddModelInput::default()
                },
                AddModelInput {
                    id: "g1/b".into(),
                    ..AddModelInput::default()
                },
            ],
        )
        .unwrap();
    let ids = vec!["g1/a".to_owned(), "g1/b".to_owned()];

    store
        .set_models_enabled(&id, &ids, Toggle::Disabled)
        .unwrap();
    assert!(
        store.snapshot().providers[0]
            .models
            .iter()
            .all(|m| !m.enabled)
    );
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    assert!(
        reopened.snapshot().providers[0]
            .models
            .iter()
            .all(|m| !m.enabled)
    );

    store
        .set_models_enabled(&id, &ids, Toggle::Enabled)
        .unwrap();
    assert!(
        store.snapshot().providers[0]
            .models
            .iter()
            .all(|m| m.enabled)
    );

    // One unknown id leaves every model as it was.
    let mixed = vec!["g1/a".to_owned(), "missing".to_owned()];
    assert!(
        store
            .set_models_enabled(&id, &mixed, Toggle::Disabled)
            .is_err()
    );
    assert!(
        store.snapshot().providers[0]
            .models
            .iter()
            .all(|m| m.enabled)
    );
}

#[test]
fn system_one_models_are_excluded_from_chat_catalog_but_available_for_auto_review() {
    let (_dir, store) = temp_store();
    let (chat_pid, _) = store
        .create_provider(
            "openrouter",
            "https://openrouter.ai/api/v1",
            ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-1234567890"),
        )
        .unwrap();
    store
        .add_models(
            &chat_pid,
            vec![
                AddModelInput {
                    id: "openai/gpt-5".into(),
                    display_name: "GPT-5".into(),
                    ..AddModelInput::default()
                },
                AddModelInput {
                    id: "perplexity/pplx-decider-flash-v1.3:free".into(),
                    display_name: "Decider Flash".into(),
                    protocol: Some(ProtocolKind::SystemOne),
                    ..AddModelInput::default()
                },
            ],
        )
        .unwrap();

    let (sys_pid, _) = store
        .create_provider(
            "typesafe",
            "https://api.typesafe.ai/v1",
            ProtocolKind::SystemOne,
            Some("k1"),
            Some("sk-1234567890"),
        )
        .unwrap();
    store
        .add_models(
            &sys_pid,
            vec![AddModelInput {
                id: "jev-1.14".into(),
                display_name: "Jev 1.14".into(),
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let chat_model_id = custom_model_id(&chat_pid, "openai/gpt-5");
    let override_sys_id = custom_model_id(&chat_pid, "perplexity/pplx-decider-flash-v1.3:free");
    let provider_sys_id = custom_model_id(&sys_pid, "jev-1.14");

    let catalog = store.configured_models();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id, chat_model_id);
    assert!(store.model(&chat_model_id).is_some());
    assert!(store.model(&override_sys_id).is_none());
    assert!(store.model(&provider_sys_id).is_none());

    assert_eq!(
        store.auto_review_model(&override_sys_id).map(|(_, p)| p),
        Some(ProtocolKind::SystemOne)
    );
    assert_eq!(
        store.auto_review_model(&provider_sys_id).map(|(_, p)| p),
        Some(ProtocolKind::SystemOne)
    );
    assert_eq!(
        store.resolve_call(&override_sys_id).unwrap().protocol,
        ProtocolKind::SystemOne
    );
    assert_eq!(
        store.resolve_call(&provider_sys_id).unwrap().protocol,
        ProtocolKind::SystemOne
    );
}

#[test]
fn encrypts_api_keys_at_rest_and_rejects_plaintext_or_missing_master_key() {
    let (dir, store) = temp_store();
    let secret = "sk-top-secret-never-on-disk-987654";
    let (id, _) = store
        .create_provider(
            "encrypted",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            Some("primary"),
            Some(secret),
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let disk_json = fs::read_to_string(dir.path().join("providers.json")).unwrap();
    assert!(
        !disk_json.contains(secret),
        "providers.json must never contain plaintext API keys"
    );
    assert!(
        disk_json.contains(crate::storage::credentials::ENCRYPTED_PREFIX),
        "providers.json must store keys with the enc:v1: ciphertext prefix"
    );
    assert!(
        dir.path().join("credential.key").is_file(),
        "credential.key must be created alongside providers.json"
    );

    let full_id = custom_model_id(&id, "gpt-5");
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    assert_eq!(
        reopened.resolve_call(&full_id).unwrap().secret,
        secret,
        "reopened store must transparently decrypt API keys into memory"
    );
    assert_eq!(
        reopened.snapshot().providers[0].keys[0].masked_secret,
        mask_secret(secret),
        "snapshot must mask the decrypted key rather than the ciphertext"
    );

    // Reject a hand-edited providers.json with a plaintext key.
    let plaintext_json =
        disk_json.replace(
            serde_json::from_str::<serde_json::Value>(&disk_json).unwrap()["providers"][0]["keys"]
                [0]["secret"]
                .as_str()
                .unwrap(),
            secret,
        );
    let plaintext_dir = tempfile::tempdir().unwrap();
    fs::write(plaintext_dir.path().join("providers.json"), plaintext_json).unwrap();
    fs::copy(
        dir.path().join("credential.key"),
        plaintext_dir.path().join("credential.key"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(
            plaintext_dir.path().join("credential.key"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    assert!(
        Store::open(plaintext_dir.path().join("providers.json")).is_err(),
        "plaintext secrets on disk must be rejected"
    );

    // Removing credential.key must fail loading encrypted secrets.
    fs::remove_file(dir.path().join("credential.key")).unwrap();
    assert!(
        Store::open(dir.path().join("providers.json")).is_err(),
        "loading encrypted providers.json without credential.key must fail"
    );
}

#[test]
fn persists_and_validates_per_model_extra_params() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "extra",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-extra-123456"),
        )
        .unwrap();

    // Accepts JSON string or JSON object for `extraParams`.
    let draft: AddModelDraft = serde_json::from_value(serde_json::json!({
        "id": "gpt-custom",
        "displayName": "GPT Custom",
        "extraParams": "{\"temperature\":0.3,\"user\":\"{{SessionId}}\"}"
    }))
    .unwrap();
    store.add_model_drafts(&id, vec![draft]).unwrap();

    let full_id = custom_model_id(&id, "gpt-custom");
    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let target = reopened.resolve_call(&full_id).unwrap();
    assert_eq!(
        target.extra_params,
        Some(serde_json::json!({"temperature": 0.3, "user": "{{SessionId}}"}))
    );

    // Rejects non-object and protected protocol keys.
    let mut bad_type = update("gpt-custom");
    bad_type.extra_params = Some(serde_json::json!([1, 2, 3]));
    assert!(
        reopened.update_models(&id, vec![bad_type]).is_err(),
        "array extra_params must be rejected"
    );
    let mut bad_key = update("gpt-custom");
    bad_key.extra_params = Some(serde_json::json!({"model": "hijack"}));
    assert!(
        reopened.update_models(&id, vec![bad_key]).is_err(),
        "protocol-owned key in extra_params must be rejected"
    );
}

#[test]
fn syncs_reveals_and_rotates_multiple_api_keys() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "multi-key",
            "https://example.com/v1",
            ProtocolKind::OpenAiChat,
            Some("Key 1"),
            Some("sk-first-secret-1111"),
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "m1".into(),
                ..Default::default()
            }],
        )
        .unwrap();

    let initial = store.reveal_keys(&id).unwrap();
    assert_eq!(initial.len(), 1);
    let first_id = initial[0].id.clone();

    // Sync: keep first key (without re-sending secret), add second (enabled) and third (disabled).
    let drafts: Vec<SyncKeyDraft> = serde_json::from_value(serde_json::json!([
        { "id": first_id, "label": "Primary", "secret": null, "enabled": true },
        { "label": "Secondary", "secret": "sk-second-secret-2222", "enabled": true },
        { "label": "Backup", "secret": "sk-third-secret-3333", "enabled": false }
    ]))
    .unwrap();
    store.sync_keys(&id, drafts).unwrap();

    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let revealed = reopened.reveal_keys(&id).unwrap();
    assert_eq!(revealed.len(), 3);
    assert_eq!(revealed[0].id, first_id);
    assert_eq!(revealed[0].label, "Primary");
    assert_eq!(revealed[0].secret, "sk-first-secret-1111");
    assert!(revealed[0].enabled);
    assert_eq!(revealed[1].secret, "sk-second-secret-2222");
    assert!(revealed[1].enabled);
    assert_eq!(revealed[2].secret, "sk-third-secret-3333");
    assert!(!revealed[2].enabled);

    // Round-robin rotates across enabled keys only (skipping disabled third key).
    let full_id = custom_model_id(&id, "m1");
    let seq: Vec<String> = (0..4)
        .map(|_| reopened.resolve_call(&full_id).unwrap().secret)
        .collect();
    assert_eq!(
        seq,
        vec![
            "sk-first-secret-1111",
            "sk-second-secret-2222",
            "sk-first-secret-1111",
            "sk-second-secret-2222",
        ]
    );

    // Invalid sync (new key with empty secret) fails atomically without mutating existing keys.
    let bad: Vec<SyncKeyDraft> = serde_json::from_value(serde_json::json!([
        { "id": first_id, "label": "Mutated", "secret": null, "enabled": false },
        { "label": "Blank", "secret": "   ", "enabled": true }
    ]))
    .unwrap();
    assert!(reopened.sync_keys(&id, bad).is_err());
    assert_eq!(reopened.reveal_keys(&id).unwrap().len(), 3);
    assert!(reopened.reveal_keys(&id).unwrap()[0].enabled);
}

#[test]
fn routes_models_to_matching_api_keys_and_rejects_disabled_group_keys() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "relay",
            "https://relay.example/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();

    let drafts: Vec<SyncKeyDraft> = serde_json::from_value(serde_json::json!([
        { "label": "GPT-A", "secret": "sk-gpt-a", "enabled": true, "models": ["gpt-6.3-astra", "gpt-6.2"] },
        { "label": "GPT-B", "secret": "sk-gpt-b", "enabled": true, "models": ["gpt-6.3-astra"] },
        { "label": "Grok", "secret": "sk-grok", "enabled": true, "models": ["grok-4.7"] },
        { "label": "Claude", "secret": "sk-claude", "enabled": true, "models": ["claude-opus-5-5"] }
    ]))
    .unwrap();
    store.sync_keys(&id, drafts).unwrap();
    store
        .add_models(
            &id,
            [
                "gpt-6.3-astra",
                "grok-4.7",
                "claude-opus-5-5",
                "manual-hidden",
            ]
            .into_iter()
            .map(|model_id| AddModelInput {
                id: model_id.into(),
                ..Default::default()
            })
            .collect(),
        )
        .unwrap();

    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let gpt_seq: Vec<String> = (0..4)
        .map(|_| {
            reopened
                .resolve_call(&custom_model_id(&id, "gpt-6.3-astra"))
                .unwrap()
                .secret
        })
        .collect();
    assert_eq!(
        gpt_seq,
        vec!["sk-gpt-a", "sk-gpt-b", "sk-gpt-a", "sk-gpt-b"]
    );
    assert_eq!(
        reopened.resolve_test(&id, "grok-4.7").unwrap().secret,
        "sk-grok"
    );
    assert_eq!(
        reopened
            .resolve_test(&id, "claude-opus-5-5")
            .unwrap()
            .secret,
        "sk-claude"
    );
    assert!(reopened.resolve_test(&id, "manual-hidden").is_ok());

    let claude_key_id = reopened.reveal_keys(&id).unwrap()[3].id.clone();
    reopened
        .set_key_enabled(&id, &claude_key_id, Toggle::Disabled)
        .unwrap();
    let err = reopened
        .resolve_test(&id, "claude-opus-5-5")
        .unwrap_err()
        .to_string();
    assert!(err.contains("claude-opus-5-5"), "unexpected error: {err}");
    assert_eq!(
        reopened.resolve_test(&id, "grok-4.7").unwrap().secret,
        "sk-grok"
    );
}

#[test]
fn preserves_key_models_on_rename_and_clears_on_secret_or_scope_change() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "relay",
            "https://relay.example/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    let drafts: Vec<SyncKeyDraft> = serde_json::from_value(serde_json::json!([
        { "label": "GPT", "secret": "sk-gpt", "enabled": true, "models": ["gpt-6.3-astra", "gpt-6.2"] },
        { "label": "Grok", "secret": "sk-grok", "enabled": true, "models": ["grok-4.7"] }
    ]))
    .unwrap();
    store.sync_keys(&id, drafts).unwrap();

    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let revealed = reopened.reveal_keys(&id).unwrap();
    let patch: Vec<SyncKeyDraft> = serde_json::from_value(serde_json::json!([
        { "id": revealed[0].id, "label": "GPT Renamed", "secret": null, "enabled": true },
        { "id": revealed[1].id, "label": "Grok Rotated", "secret": "sk-grok-new", "enabled": true }
    ]))
    .unwrap();
    reopened.sync_keys(&id, patch).unwrap();
    let after = reopened.reveal_keys(&id).unwrap();
    assert_eq!(after[0].label, "GPT Renamed");
    assert_eq!(
        after[0].models.as_deref(),
        Some(&["gpt-6.3-astra".to_owned(), "gpt-6.2".to_owned()][..])
    );
    assert_eq!(after[1].label, "Grok Rotated");
    assert_eq!(after[1].models, None);

    reopened
        .update_provider(
            &id,
            "relay",
            "https://relay.example/v1",
            ProtocolKind::OpenAiResponses,
        )
        .unwrap();
    assert_eq!(reopened.reveal_keys(&id).unwrap()[0].models, None);
}

#[test]
fn persists_normalizes_and_clears_model_default_presets_across_reload_and_backup() {
    let (dir, store) = temp_store();
    let (id, _) = store
        .create_provider(
            "presets",
            "https://presets.example/v1",
            ProtocolKind::Anthropic,
            Some("main"),
            Some("sk-presets-key"),
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "claude-opus".into(),
                display_name: "Claude Opus".into(),
                context_window: Some(500_000),
                default_context: Some(" 500K ".into()),
                default_effort: Some(" HIGH ".into()),
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let reopened = Store::open(dir.path().join("providers.json")).unwrap();
    let model = &reopened.snapshot().providers[0].models[0];
    assert_eq!(model.default_context.as_deref(), Some("500k"));
    assert_eq!(model.default_effort.as_deref(), Some("high"));
    let catalog = reopened.configured_models();
    assert_eq!(catalog[0].default_context.as_deref(), Some("500k"));
    assert_eq!(catalog[0].default_effort.as_deref(), Some("high"));

    // Export and import round-trip preserves both presets.
    let exported = reopened.export_records(SecretPolicy::Include);
    let dst_dir = tempfile::tempdir().unwrap();
    let dst = Store::open(dst_dir.path().join("providers.json")).unwrap();
    dst.import_records(
        &exported,
        ProviderImportMode::Replace,
        SecretPolicy::Include,
    )
    .unwrap();
    let imported = &dst.snapshot().providers[0].models[0];
    assert_eq!(imported.default_context.as_deref(), Some("500k"));
    assert_eq!(imported.default_effort.as_deref(), Some("high"));

    // Custom numeric context and "off" -> "none" normalize cleanly.
    let mut patch = update("claude-opus");
    patch.context_window = Some(128_000);
    patch.default_context = Some("128k".into());
    patch.default_effort = Some("Off".into());
    reopened.update_models(&id, vec![patch]).unwrap();
    let updated = &reopened.snapshot().providers[0].models[0];
    assert_eq!(updated.default_context.as_deref(), Some("128000"));
    assert_eq!(updated.default_effort.as_deref(), Some("none"));

    // Blank context and "default" effort clear both presets back to None.
    let mut clear = update("claude-opus");
    clear.default_context = Some("   ".into());
    clear.default_effort = Some("Default".into());
    reopened.update_models(&id, vec![clear]).unwrap();
    let cleared = &reopened.snapshot().providers[0].models[0];
    assert_eq!(cleared.default_context, None);
    assert_eq!(cleared.default_effort, None);

    // Invalid context or effort values are rejected without mutating saved data.
    let mut bad_context = update("claude-opus");
    bad_context.default_context = Some("gigantic".into());
    assert!(reopened.update_models(&id, vec![bad_context]).is_err());
    let mut bad_effort = update("claude-opus");
    bad_effort.default_effort = Some("ultra".into());
    assert!(reopened.update_models(&id, vec![bad_effort]).is_err());
}

#[test]
fn legacy_model_without_default_fast_defaults_to_false() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("providers.json");
    fs::write(
        &store_path,
        serde_json::json!({
            "version": 1,
            "providers": [{
                "id": "legacy",
                "name": "Legacy",
                "kind": "custom",
                "baseUrl": "https://legacy.example/v1",
                "protocol": "openai-chat",
                "enabled": true,
                "keys": [],
                "models": [{
                    "id": "gpt-5",
                    "displayName": "GPT-5",
                    "fast": true,
                    "enabled": true
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let legacy = Store::open(store_path).unwrap();
    assert!(
        !legacy.snapshot().providers[0].models[0].default_fast,
        "legacy models without defaultFast must default to false"
    );
}

#[test]
fn persists_and_preserves_model_default_fast_across_reload_catalog_refresh_and_backup() {
    let (dir, store) = temp_store();
    let store_path = dir.path().join("providers.json");

    // Enabling default_fast on a fast-capable model persists across reload and catalog view.
    let (id, _) = store
        .create_provider(
            "fast-presets",
            "https://fast.example/v1",
            ProtocolKind::OpenAiChat,
            Some("main"),
            Some("sk-fast-key"),
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                fast: true,
                default_fast: true,
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let reopened = Store::open(store_path).unwrap();
    assert!(
        reopened.snapshot().providers[0].models[0].default_fast,
        "default_fast must persist across reload"
    );
    assert!(
        reopened.configured_models()[0].default_fast,
        "configured_models must expose default_fast"
    );

    // Channel catalog refresh / adding models preserves existing model's default_fast.
    reopened
        .add_models(
            &id,
            vec![
                AddModelInput {
                    id: "gpt-5".into(),
                    display_name: "GPT-5 Refreshed".into(),
                    fast: true,
                    default_fast: false,
                    ..AddModelInput::default()
                },
                AddModelInput {
                    id: "gpt-5-mini".into(),
                    display_name: "GPT-5 Mini".into(),
                    fast: true,
                    ..AddModelInput::default()
                },
            ],
        )
        .unwrap();
    let after_refresh = reopened.snapshot();
    assert!(
        after_refresh.providers[0].models[0].default_fast,
        "catalog refresh must preserve existing model default_fast"
    );
    assert!(
        !after_refresh.providers[0].models[1].default_fast,
        "newly added models default to default_fast = false"
    );

    // Export and import round-trip preserves default_fast.
    let exported = reopened.export_records(SecretPolicy::Include);
    let dst_dir = tempfile::tempdir().unwrap();
    let dst = Store::open(dst_dir.path().join("providers.json")).unwrap();
    dst.import_records(
        &exported,
        ProviderImportMode::Replace,
        SecretPolicy::Include,
    )
    .unwrap();
    assert!(
        dst.snapshot().providers[0].models[0].default_fast,
        "backup import must preserve default_fast"
    );
}

#[test]
fn clears_invalid_default_fast_when_fast_capability_is_disabled_on_update_and_disk_load() {
    let (dir, store) = temp_store();
    let store_path = dir.path().join("providers.json");
    let (id, _) = store
        .create_provider(
            "fast-clear",
            "https://fast.example/v1",
            ProtocolKind::OpenAiChat,
            Some("main"),
            Some("sk-fast-clear"),
        )
        .unwrap();
    store
        .add_models(
            &id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                fast: true,
                default_fast: true,
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    // Disabling fast capability clears default_fast even if the update passes default_fast = true.
    let mut disable_fast = update("gpt-5");
    disable_fast.fast = false;
    disable_fast.default_fast = true;
    store.update_models(&id, vec![disable_fast]).unwrap();
    let disabled = &store.snapshot().providers[0].models[0];
    assert!(!disabled.fast, "fast capability should be disabled");
    assert!(
        !disabled.default_fast,
        "disabling fast capability must clear default_fast"
    );
    let on_disk = fs::read_to_string(&store_path).unwrap();
    assert!(
        !on_disk.contains("\"defaultFast\""),
        "default_fast = false should be omitted from serialized providers.json"
    );

    // Corrupt/hand-edited on-disk config with fast = false and defaultFast = true falls back to false.
    let invalid_dir = tempfile::tempdir().unwrap();
    let invalid_path = invalid_dir.path().join("providers.json");
    fs::write(
        &invalid_path,
        serde_json::json!({
            "version": 1,
            "providers": [{
                "id": "broken",
                "name": "Broken",
                "kind": "custom",
                "baseUrl": "https://broken.example/v1",
                "protocol": "openai-chat",
                "enabled": true,
                "keys": [],
                "models": [{
                    "id": "gpt-5",
                    "displayName": "GPT-5",
                    "fast": false,
                    "defaultFast": true,
                    "enabled": true
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let sanitized = Store::open(invalid_path).unwrap();
    assert!(
        !sanitized.snapshot().providers[0].models[0].default_fast,
        "invalid fast=false + defaultFast=true on disk must fall back to false"
    );
}
