use std::sync::Arc;

use tempfile::TempDir;

use super::*;
use crate::{
    backend::{
        ContextPreset,
        catalog::OfficialModels,
        image_gen::{ImageGenCredentialSource, ImageGenMode, ImageGenPatch, ImageGenProtocol},
        web_tools::{
            FetchProviderKind, SearchProviderKind, SearchProviderPatch, WebToolMode, WebToolsPatch,
        },
    },
    loop_service::{AskQuestionGuidance, AskQuestionMode, AskQuestionSettings, SubagentMode},
    providers::{AddModelInput, ModelHeader, ProtocolKind, Toggle},
};

struct TestEnv {
    dir: TempDir,
    stores: BackupStores,
    providers: ProviderStore,
    catalog: Arc<CatalogSettings>,
    web_tools: Arc<WebToolsSettings>,
    image_gen: Arc<ImageGenSettings>,
}

impl TestEnv {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let magpie_cfg = root.join("magpie-cfg");
        let magpie_cache = root.join("magpie-cache");
        fs::create_dir_all(&magpie_cfg).unwrap();
        fs::create_dir_all(&magpie_cache).unwrap();

        let providers = ProviderStore::at_with_local_magpie(
            root.join("providers.json"),
            magpie_cfg.to_str().unwrap(),
            magpie_cache.to_str().unwrap(),
        )
        .unwrap();
        let catalog = Arc::new(CatalogSettings::at(root.join("catalog.json")));
        let web_tools = Arc::new(WebToolsSettings::at(root.join("web-tools.json")));
        let image_gen = Arc::new(ImageGenSettings::at(root.join("image-gen.json")));
        let stores = BackupStores::new(
            providers.clone(),
            Arc::clone(&catalog),
            Arc::clone(&web_tools),
            Arc::clone(&image_gen),
        );
        Self {
            dir,
            stores,
            providers,
            catalog,
            web_tools,
            image_gen,
        }
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }
}

fn sample_client_state() -> BackupClientState {
    BackupClientState {
        preferred_proxy_port: Some(41234),
        grok_cli: GrokCliSettings {
            prompt_suggestions: false,
            prompt_suggestions_model: Some("custom:acme/gpt-5".into()),
            prompt_suggestions_reasoning_effort: Some("low".into()),
            turn_summary: false,
            title_refresh: true,
            session_recap: false,
            session_summary_model: Some("custom:acme/gpt-5".into()),
            session_summary_reasoning_effort: Some("high".into()),
        },
        desktop: BackupDesktopPreferences {
            show_dock_icon: false,
            silent_start: true,
            interface_font: InterfaceFont::Enhanced,
        },
        ui: BackupUiPreferences {
            appearance: AppAppearance::Dark,
            locale: Some("en-US".into()),
            auto_update_check: false,
        },
    }
}

fn seed_source(env: &TestEnv) -> String {
    let (acme_id, _) = env
        .providers
        .create_provider(
            "Acme",
            "https://acme.example/v1",
            ProtocolKind::OpenAiResponses,
            Some("Primary"),
            Some("sk-acme-secret-123456"),
        )
        .unwrap();
    env.providers
        .add_models(
            &acme_id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                headers: vec![ModelHeader {
                    name: "x-custom-auth".into(),
                    value: "header-secret-xyz".into(),
                }],
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    env.catalog
        .set_default_context(ContextPreset::K500)
        .unwrap();
    env.catalog
        .set_official_models(OfficialModels::Hidden)
        .unwrap();
    env.catalog
        .set_auto_review_model(Some(format!("custom:{acme_id}/gpt-5")))
        .unwrap();
    env.catalog
        .set_auto_review_reasoning_effort(Some("medium".into()))
        .unwrap();
    env.catalog
        .set_commit_message_model(Some(format!("custom:{acme_id}/gpt-5")))
        .unwrap();
    env.catalog
        .set_ask_question(AskQuestionSettings {
            enabled_modes: vec![AskQuestionMode::Agent],
            anti_tool_description: false,
            guidance: AskQuestionGuidance::Full,
            anti_user_rule: true,
            anti_system_reminder: true,
            auto_reject_first: true,
        })
        .unwrap();
    env.catalog.set_subagent_mode(SubagentMode::Async).unwrap();

    env.web_tools
        .update(&WebToolsPatch {
            search_mode: WebToolMode::Local,
            search_providers: vec![SearchProviderPatch {
                kind: SearchProviderKind::Tavily,
                enabled: true,
                api_key: Some("tvly-secret-999999".into()),
                base_url: None,
                model_id: None,
                reasoning_effort: None,
                grok_protocol: None,
                grok_x_search: None,
            }],
            search_parallel: true,
            search_max_results: 15,
            fetch_mode: WebToolMode::Local,
            fetch_provider: FetchProviderKind::Jina,
            fetch_andi_api_key: None,
            fetch_andi_base_url: None,
            fetch_jina_api_key: Some("jina-secret-888888".into()),
            fetch_firecrawl_api_key: None,
            fetch_firecrawl_base_url: None,
        })
        .unwrap();

    env.image_gen
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::Gemini,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: Some("imagen-4".into()),
            base_url: Some("https://img.example/v1".into()),
            api_key: Some("img-secret-777777".into()),
        })
        .unwrap();

    acme_id
}

fn assert_full_replace_state(dst: &TestEnv, acme_id: &str, imported: &BackupImportResult) {
    let dst_providers = dst.providers.snapshot();
    assert!(
        dst_providers.providers.iter().any(|p| p.id == acme_id),
        "imported custom provider must exist"
    );
    assert!(
        !dst_providers
            .providers
            .iter()
            .any(|p| p.name == "LocalOnly"),
        "replace mode must drop local-only custom providers"
    );
    assert!(
        dst_providers
            .providers
            .iter()
            .any(|p| p.kind == crate::providers::ProviderKind::LocalMagpie),
        "Local Magpie singleton must remain present"
    );
    assert_eq!(dst.catalog.default_context(), ContextPreset::K500);
    assert!(dst.catalog.hide_official_models());
    assert_eq!(
        dst.catalog.auto_review_model().as_deref(),
        Some(format!("custom:{acme_id}/gpt-5").as_str())
    );
    assert_eq!(dst.catalog.subagent_mode(), SubagentMode::Async);
    assert_eq!(
        dst.web_tools.config().fetch.jina_api_key,
        "jina-secret-888888"
    );
    assert_eq!(dst.image_gen.config().api_key, "img-secret-777777");
    assert_eq!(
        imported.imported_client_state.harness,
        Some(BackupPortPreference {
            preferred_proxy_port: Some(41234),
        })
    );
    assert_eq!(
        imported.imported_client_state.desktop,
        Some(sample_client_state().desktop)
    );
    assert_eq!(
        imported.imported_client_state.ui,
        Some(sample_client_state().ui)
    );
}

#[tokio::test]
async fn plaintext_export_inspect_and_full_replace_round_trip() {
    let src = TestEnv::new();
    let acme_id = seed_source(&src);
    let backup_path = src.path("full-backup.json");

    let exported = src
        .stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();
    assert!(!exported.encrypted, "expected plaintext export");
    assert!(exported.includes_secrets, "expected secrets included");
    assert_eq!(exported.custom_provider_count, 1);
    assert_eq!(exported.model_count, 1);
    assert_eq!(exported.key_count, 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&backup_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "backup file must be owner-read/write only");
    }

    let dst = TestEnv::new();
    dst.providers
        .create_provider(
            "LocalOnly",
            "https://local.example/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    let auto_review_rx = dst.catalog.subscribe_auto_review();
    let subagent_rx = dst.catalog.subscribe_subagent_mode();

    let inspected = dst.stores.inspect_path(&backup_path, None).unwrap();
    assert_eq!(inspected.status, BackupInspectStatus::Ready);
    let preview = inspected.preview.unwrap();
    assert_eq!(preview.custom_provider_count, 1);
    assert!(preview.sections.contains(&BackupSection::Providers));
    assert!(preview.sections.contains(&BackupSection::Catalog));
    assert!(preview.sections.contains(&BackupSection::WebTools));
    assert!(preview.sections.contains(&BackupSection::ImageGen));

    let imported = dst
        .stores
        .import_from_path(&BackupImportRequest {
            path: backup_path,
            expected_digest: inspected.content_digest,
            scope: BackupImportScope::All,
            mode: BackupImportMode::Replace,
            password: None,
        })
        .await
        .unwrap();
    assert_eq!(imported.scope, BackupImportScope::All);
    assert_eq!(imported.added_providers, 1);
    assert_eq!(imported.preserved_providers, 0);
    assert!(auto_review_rx.has_changed().unwrap());
    assert!(subagent_rx.has_changed().unwrap());
    assert_full_replace_state(&dst, &acme_id, &imported);
}

#[tokio::test]
async fn encrypted_backup_prompts_rejects_wrong_password_and_imports_with_right_password() {
    let src = TestEnv::new();
    let _acme = seed_source(&src);
    let backup_path = src.path("encrypted-backup.json");

    let exported = src
        .stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: Some("correct-horse-battery".into()),
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();
    assert!(exported.encrypted);

    let raw = fs::read_to_string(&backup_path).unwrap();
    assert!(
        !raw.contains("sk-acme-secret-123456"),
        "encrypted backup must not contain plaintext secrets"
    );
    assert!(
        !raw.contains("tvly-secret-999999"),
        "encrypted backup must not contain plaintext web tool keys"
    );

    let dst = TestEnv::new();
    let needs_pw = dst.stores.inspect_path(&backup_path, None).unwrap();
    assert_eq!(needs_pw.status, BackupInspectStatus::NeedsPassword);
    assert!(needs_pw.preview.is_none());

    let wrong_pw = dst
        .stores
        .inspect_path(&backup_path, Some("wrong-password"))
        .unwrap();
    assert_eq!(wrong_pw.status, BackupInspectStatus::WrongPassword);
    assert!(wrong_pw.preview.is_none());

    let ready = dst
        .stores
        .inspect_path(&backup_path, Some("correct-horse-battery"))
        .unwrap();
    assert_eq!(ready.status, BackupInspectStatus::Ready);
    assert_eq!(ready.preview.unwrap().custom_provider_count, 1);

    let imported = dst
        .stores
        .import_from_path(&BackupImportRequest {
            path: backup_path,
            expected_digest: ready.content_digest,
            scope: BackupImportScope::All,
            mode: BackupImportMode::Merge,
            password: Some("correct-horse-battery".into()),
        })
        .await
        .unwrap();
    assert_eq!(imported.custom_provider_count, 1);
    assert_eq!(dst.image_gen.config().api_key, "img-secret-777777");
}

fn seed_destination_tool_secrets(dst: &TestEnv) {
    dst.web_tools
        .update(&WebToolsPatch {
            search_mode: WebToolMode::Local,
            search_providers: vec![SearchProviderPatch {
                kind: SearchProviderKind::Tavily,
                enabled: false,
                api_key: Some("tvly-local-keep".into()),
                base_url: None,
                model_id: None,
                reasoning_effort: None,
                grok_protocol: None,
                grok_x_search: None,
            }],
            search_parallel: false,
            search_max_results: 10,
            fetch_mode: WebToolMode::Local,
            fetch_provider: FetchProviderKind::Builtin,
            fetch_andi_api_key: None,
            fetch_andi_base_url: None,
            fetch_jina_api_key: Some("jina-local-keep".into()),
            fetch_firecrawl_api_key: None,
            fetch_firecrawl_base_url: None,
        })
        .unwrap();
    dst.image_gen
        .update(&ImageGenPatch {
            mode: ImageGenMode::Upstream,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: None,
            base_url: None,
            api_key: Some("img-local-keep".into()),
        })
        .unwrap();
}

async fn seed_destination_with_local_secrets(src: &TestEnv, acme_id: &str) -> TestEnv {
    let seed_full_path = src.path("seed-dst.json");
    src.stores
        .export_to_path(&BackupExportRequest {
            path: seed_full_path.clone(),
            include_secrets: true,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();
    let dst = TestEnv::new();
    let seed_digest = dst
        .stores
        .inspect_path(&seed_full_path, None)
        .unwrap()
        .content_digest;
    dst.stores
        .import_from_path(&BackupImportRequest {
            path: seed_full_path,
            expected_digest: seed_digest,
            scope: BackupImportScope::ProvidersOnly,
            mode: BackupImportMode::Replace,
            password: None,
        })
        .await
        .unwrap();
    dst.providers
        .update_provider(
            acme_id,
            "Acme Old",
            "https://old.example/v1",
            ProtocolKind::OpenAiChat,
        )
        .unwrap();
    let existing_key_id = dst
        .providers
        .snapshot()
        .providers
        .into_iter()
        .find(|p| p.id == acme_id)
        .unwrap()
        .keys[0]
        .id
        .clone();
    dst.providers
        .update_key(
            acme_id,
            &existing_key_id,
            "LocalKey",
            Some("sk-dst-local-key-0001"),
        )
        .unwrap();
    dst.providers
        .update_models(
            acme_id,
            vec![crate::providers::ModelUpdate {
                model_id: "gpt-5".into(),
                display_name: "Old GPT-5".into(),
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
                call_id_policy: crate::providers::CallIdPolicy::default(),
                system_prompt: None,
                headers: vec![ModelHeader {
                    name: "x-local-header".into(),
                    value: "keep-me".into(),
                }],
                extra_params: None,
            }],
        )
        .unwrap();
    dst.providers
        .create_provider(
            "KeepMe",
            "https://keep.example/v1",
            ProtocolKind::Anthropic,
            Some("KeepKey"),
            Some("sk-keep-me-12345"),
        )
        .unwrap();
    seed_destination_tool_secrets(&dst);
    dst
}

#[tokio::test]
async fn redacted_export_strips_secrets_and_merge_preserves_existing_local_keys() {
    let src = TestEnv::new();
    let acme_id = seed_source(&src);
    let backup_path = src.path("redacted-backup.json");

    let exported = src
        .stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: false,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();
    assert!(!exported.includes_secrets);
    assert_eq!(exported.key_count, 0);

    let raw = fs::read_to_string(&backup_path).unwrap();
    for leaked in [
        "sk-acme-secret-123456",
        "header-secret-xyz",
        "tvly-secret-999999",
        "jina-secret-888888",
        "img-secret-777777",
    ] {
        assert!(
            !raw.contains(leaked),
            "redacted backup leaked secret '{leaked}'"
        );
    }

    let dst = seed_destination_with_local_secrets(&src, &acme_id).await;
    let digest = dst
        .stores
        .inspect_path(&backup_path, None)
        .unwrap()
        .content_digest;
    let imported = dst
        .stores
        .import_from_path(&BackupImportRequest {
            path: backup_path,
            expected_digest: digest,
            scope: BackupImportScope::All,
            mode: BackupImportMode::Merge,
            password: None,
        })
        .await
        .unwrap();
    assert_eq!(imported.updated_providers, 1);
    assert_eq!(imported.preserved_providers, 1);
    assert_eq!(imported.custom_provider_count, 2);

    let dst_snap = dst.providers.snapshot();
    let acme = dst_snap.providers.iter().find(|p| p.id == acme_id).unwrap();
    assert_eq!(acme.base_url, "https://acme.example/v1");
    assert_eq!(acme.protocol, ProtocolKind::OpenAiResponses);
    assert_eq!(
        acme.keys.len(),
        1,
        "local keys must be preserved on redacted merge"
    );
    assert_eq!(acme.keys[0].label, "LocalKey");
    let model = acme.models.iter().find(|m| m.id == "gpt-5").unwrap();
    assert_eq!(model.display_name, "GPT-5");
    assert_eq!(
        model.headers.len(),
        1,
        "local model headers must be preserved"
    );
    assert_eq!(model.headers[0].value, "keep-me");
    assert!(
        dst_snap.providers.iter().any(|p| p.name == "KeepMe"),
        "merge mode must keep local-only provider"
    );
    let tavily = dst
        .web_tools
        .config()
        .search
        .providers
        .into_iter()
        .find(|p| p.kind == SearchProviderKind::Tavily)
        .unwrap();
    assert!(tavily.enabled);
    assert_eq!(tavily.api_key, "tvly-local-keep");
    assert_eq!(dst.web_tools.config().fetch.jina_api_key, "jina-local-keep");
    assert_eq!(dst.image_gen.config().api_key, "img-local-keep");
}

#[tokio::test]
async fn providers_only_scope_leaves_all_other_settings_untouched() {
    let src = TestEnv::new();
    let acme_id = seed_source(&src);
    let backup_path = src.path("providers-only-test.json");
    src.stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();

    let dst = TestEnv::new();
    dst.providers
        .create_provider(
            "LocalOnly",
            "https://local.example/v1",
            ProtocolKind::OpenAiChat,
            None,
            None,
        )
        .unwrap();
    dst.catalog
        .set_default_context(ContextPreset::K800)
        .unwrap();
    dst.catalog.set_subagent_mode(SubagentMode::Sync).unwrap();
    dst.image_gen
        .update(&ImageGenPatch {
            mode: ImageGenMode::Upstream,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Provider,
            provider_id: None,
            model: None,
            base_url: None,
            api_key: Some("stay-untouched".into()),
        })
        .unwrap();
    let digest = dst
        .stores
        .inspect_path(&backup_path, None)
        .unwrap()
        .content_digest;

    let merged = dst
        .stores
        .import_from_path(&BackupImportRequest {
            path: backup_path.clone(),
            expected_digest: digest.clone(),
            scope: BackupImportScope::ProvidersOnly,
            mode: BackupImportMode::Merge,
            password: None,
        })
        .await
        .unwrap();
    assert_eq!(merged.scope, BackupImportScope::ProvidersOnly);
    assert_eq!(merged.added_providers, 1);
    assert_eq!(merged.preserved_providers, 1);
    assert_eq!(
        merged.imported_client_state,
        BackupImportedClientState::default()
    );
    assert_eq!(dst.catalog.default_context(), ContextPreset::K800);
    assert!(!dst.catalog.hide_official_models());
    assert_eq!(dst.catalog.subagent_mode(), SubagentMode::Sync);
    assert_eq!(dst.image_gen.config().api_key, "stay-untouched");
    let merged_providers = dst.providers.snapshot().providers;
    assert!(merged_providers.iter().any(|p| p.id == acme_id));
    assert!(merged_providers.iter().any(|p| p.name == "LocalOnly"));

    let replaced = dst
        .stores
        .import_from_path(&BackupImportRequest {
            path: backup_path,
            expected_digest: digest,
            scope: BackupImportScope::ProvidersOnly,
            mode: BackupImportMode::Replace,
            password: None,
        })
        .await
        .unwrap();
    assert_eq!(replaced.custom_provider_count, 1);
    assert_eq!(replaced.preserved_providers, 0);
    assert_eq!(
        replaced.imported_client_state,
        BackupImportedClientState::default()
    );
    assert!(
        !dst.providers
            .snapshot()
            .providers
            .iter()
            .any(|p| p.name == "LocalOnly")
    );
    assert_eq!(dst.catalog.default_context(), ContextPreset::K800);
    assert_eq!(dst.image_gen.config().api_key, "stay-untouched");
}

#[tokio::test]
async fn invalid_backups_are_rejected_without_modifying_existing_state() {
    let env = TestEnv::new();
    let (existing_id, _) = env
        .providers
        .create_provider(
            "Existing",
            "https://existing.example/v1",
            ProtocolKind::OpenAiChat,
            Some("K"),
            Some("sk-existing"),
        )
        .unwrap();
    env.providers
        .set_provider_enabled(&existing_id, Toggle::Enabled)
        .await
        .unwrap();

    // 1. Unrecognized format
    let wrong_format = env.path("wrong-format.json");
    fs::write(
        &wrong_format,
        r#"{"format":"other","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{}}"#,
    )
    .unwrap();
    assert!(env.stores.inspect_path(&wrong_format, None).is_err());

    // 2. Unsupported version
    let bad_version = env.path("bad-version.json");
    fs::write(
        &bad_version,
        r#"{"format":"cursor-byok-backup","version":99,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{}}"#,
    )
    .unwrap();
    assert!(env.stores.inspect_path(&bad_version, None).is_err());

    // 3. Invalid provider URL inside payload
    let bad_url = env.path("bad-url.json");
    let bad_url_bytes = br#"{"format":"cursor-byok-backup","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{"providers":[{"id":"bad","name":"Bad","kind":"custom","baseUrl":"ftp://nope","protocol":"openai-chat","enabled":true,"keys":[],"models":[]}]}}"#;
    fs::write(&bad_url, bad_url_bytes).unwrap();
    assert!(
        env.stores
            .import_from_path(&BackupImportRequest {
                path: bad_url,
                expected_digest: sha256_hex(bad_url_bytes),
                scope: BackupImportScope::All,
                mode: BackupImportMode::Replace,
                password: None,
            })
            .await
            .is_err()
    );

    // 4. ProvidersOnly on backup without providers section
    let no_providers = env.path("no-providers.json");
    let no_providers_bytes = br#"{"format":"cursor-byok-backup","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{"catalog":{"defaultContext":"500k"}}}"#;
    fs::write(&no_providers, no_providers_bytes).unwrap();
    assert!(
        env.stores
            .import_from_path(&BackupImportRequest {
                path: no_providers,
                expected_digest: sha256_hex(no_providers_bytes),
                scope: BackupImportScope::ProvidersOnly,
                mode: BackupImportMode::Merge,
                password: None,
            })
            .await
            .is_err()
    );

    // Existing provider must remain intact.
    let snap = env.providers.snapshot();
    assert!(
        snap.providers.iter().any(|p| p.id == existing_id),
        "failed imports must never mutate existing providers"
    );
}

#[test]
fn export_rejects_empty_encryption_password_without_writing_file() {
    let env = TestEnv::new();
    let backup_path = env.path("should-not-exist.json");
    let err = env
        .stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: Some(String::new()),
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap_err();
    assert!(
        err.to_string().contains("password"),
        "unexpected error: {err}"
    );
    assert!(
        !Path::new(&backup_path).exists(),
        "empty password must not fall back to plaintext export"
    );
}

#[tokio::test]
async fn import_rejects_backup_modified_after_preview() {
    let src = TestEnv::new();
    let _acme = seed_source(&src);
    let backup_path = src.path("changing-backup.json");
    src.stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();

    let dst = TestEnv::new();
    let inspected = dst.stores.inspect_path(&backup_path, None).unwrap();

    // Simulate the file changing on disk (e.g. cloud sync) before user confirms import.
    let mut modified = fs::read_to_string(&backup_path).unwrap();
    modified.push('\n');
    fs::write(&backup_path, modified).unwrap();

    let err = dst
        .stores
        .import_from_path(&BackupImportRequest {
            path: backup_path,
            expected_digest: inspected.content_digest,
            scope: BackupImportScope::All,
            mode: BackupImportMode::Replace,
            password: None,
        })
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("changed since preview"),
        "unexpected error: {err}"
    );
    assert!(
        dst.providers
            .snapshot()
            .providers
            .iter()
            .all(|p| p.kind != crate::providers::ProviderKind::Custom),
        "digest mismatch must reject import before mutating stores"
    );
}

#[tokio::test]
async fn failed_import_rolls_back_existing_providers_verbatim() {
    let src = TestEnv::new();
    let _acme = seed_source(&src);
    let backup_path = src.path("rollback-existing.json");
    src.stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();

    let dst = TestEnv::new();
    let (existing_id, _) = dst
        .providers
        .create_provider(
            "Original",
            "https://original.example/v1",
            ProtocolKind::OpenAiChat,
            Some("Key"),
            Some("sk-original"),
        )
        .unwrap();
    let providers_path = dst.dir.path().join("providers.json");
    let original_bytes = fs::read(&providers_path).unwrap();
    let original_exported =
        serde_json::to_value(dst.providers.export_backup(SecretPolicy::Include)).unwrap();
    fs::create_dir(dst.dir.path().join("catalog.json")).unwrap();

    let digest = dst
        .stores
        .inspect_path(&backup_path, None)
        .unwrap()
        .content_digest;
    assert!(
        dst.stores
            .import_from_path(&BackupImportRequest {
                path: backup_path,
                expected_digest: digest,
                scope: BackupImportScope::All,
                mode: BackupImportMode::Replace,
                password: None,
            })
            .await
            .is_err()
    );
    assert_eq!(
        fs::read(&providers_path).unwrap(),
        original_bytes,
        "rollback must restore exact original providers.json bytes"
    );
    let after_exported =
        serde_json::to_value(dst.providers.export_backup(SecretPolicy::Include)).unwrap();
    assert_eq!(
        after_exported, original_exported,
        "rollback must restore exact in-memory provider records including updatedAtMs"
    );
    let _ = existing_id;
}

#[tokio::test]
async fn failed_import_removes_newly_created_files_and_skips_untouched_stores() {
    let src = TestEnv::new();
    let _acme = seed_source(&src);
    let backup_path = src.path("rollback-fresh.json");
    src.stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: None,
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap();
    let digest = src
        .stores
        .inspect_path(&backup_path, None)
        .unwrap()
        .content_digest;

    let fresh = TestEnv::new();
    let fresh_providers_path = fresh.dir.path().join("providers.json");
    let fresh_catalog_path = fresh.dir.path().join("catalog.json");
    let _ = fs::remove_file(&fresh_providers_path);
    fs::create_dir(fresh.dir.path().join("web-tools.json")).unwrap();
    assert!(
        fresh
            .stores
            .import_from_path(&BackupImportRequest {
                path: backup_path,
                expected_digest: digest,
                scope: BackupImportScope::All,
                mode: BackupImportMode::Replace,
                password: None,
            })
            .await
            .is_err()
    );
    assert!(
        !fresh_providers_path.exists(),
        "rollback must remove providers.json when it did not exist before import"
    );
    assert!(
        !fresh_catalog_path.exists(),
        "rollback must remove catalog.json when it did not exist before import"
    );

    let untouched = TestEnv::new();
    let untouched_providers_path = untouched.dir.path().join("providers.json");
    let _ = fs::remove_file(&untouched_providers_path);
    fs::create_dir(untouched.dir.path().join("catalog.json")).unwrap();
    let catalog_only = untouched.path("catalog-only.json");
    let catalog_only_bytes = br#"{"format":"cursor-byok-backup","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{"catalog":{"defaultContext":"500k"}}}"#;
    fs::write(&catalog_only, catalog_only_bytes).unwrap();
    assert!(
        untouched
            .stores
            .import_from_path(&BackupImportRequest {
                path: catalog_only,
                expected_digest: sha256_hex(catalog_only_bytes),
                scope: BackupImportScope::All,
                mode: BackupImportMode::Replace,
                password: None,
            })
            .await
            .is_err()
    );
    assert!(
        !untouched_providers_path.exists(),
        "untouched providers store must not be written during rollback"
    );
}

#[test]
fn export_and_provider_store_reject_oversized_writes_preserving_existing_files() {
    let env = TestEnv::new();
    let (provider_id, _) = env
        .providers
        .create_provider(
            "Large",
            "https://large.example/v1",
            ProtocolKind::OpenAiChat,
            Some("K"),
            Some("sk-large"),
        )
        .unwrap();
    let providers_path = env.dir.path().join("providers.json");
    let before_providers = fs::read(&providers_path).unwrap();

    // Attempting to persist a >16 MiB providers.json must fail without modifying the file.
    let huge_prompt = "x".repeat(17 * 1024 * 1024);
    let store_err = env
        .providers
        .add_models(
            &provider_id,
            vec![AddModelInput {
                id: "huge".into(),
                display_name: "Huge".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: None,
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: false,
                default_fast: false,
                call_id_policy: crate::providers::CallIdPolicy::default(),
                system_prompt: Some(huge_prompt),
                headers: Vec::new(),
            }],
        )
        .unwrap_err();
    assert!(
        store_err.to_string().contains("exceeds"),
        "unexpected store error: {store_err}"
    );
    assert_eq!(
        fs::read(&providers_path).unwrap(),
        before_providers,
        "rejected write must preserve existing providers.json"
    );

    // Create a ~13 MiB provider (fits in providers.json <= 16 MiB, but once encrypted +
    // base64-encoded in backup envelope it exceeds 16 MiB).
    let medium_prompt = "y".repeat(13 * 1024 * 1024);
    env.providers
        .add_models(
            &provider_id,
            vec![AddModelInput {
                id: "medium".into(),
                display_name: "Medium".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: None,
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: false,
                default_fast: false,
                call_id_policy: crate::providers::CallIdPolicy::default(),
                system_prompt: Some(medium_prompt),
                headers: Vec::new(),
            }],
        )
        .unwrap();

    let target_path = env.path("existing-backup.json");
    fs::write(&target_path, b"keep-existing-backup").unwrap();
    let export_err = env
        .stores
        .export_to_path(&BackupExportRequest {
            path: target_path.clone(),
            include_secrets: true,
            password: Some("strong-pass".into()),
            app_version: "0.1.6".into(),
            client_state: sample_client_state(),
        })
        .unwrap_err();
    assert!(
        export_err.to_string().contains("exceeds"),
        "unexpected export error: {export_err}"
    );
    assert_eq!(
        fs::read(&target_path).unwrap(),
        b"keep-existing-backup",
        "rejected oversized export must preserve existing file"
    );
}

#[tokio::test]
async fn empty_backup_is_rejected_while_empty_providers_list_and_partial_settings_succeed() {
    let env = TestEnv::new();
    let (existing_id, _) = env
        .providers
        .create_provider(
            "KeepBeforeEmpty",
            "https://keep.example/v1",
            ProtocolKind::OpenAiChat,
            Some("K"),
            Some("sk-keep"),
        )
        .unwrap();

    // 1. Completely empty payload `{}` must be rejected on both inspect and import.
    let empty_path = env.path("empty-payload.json");
    let empty_bytes = br#"{"format":"cursor-byok-backup","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{}}"#;
    fs::write(&empty_path, empty_bytes).unwrap();
    let inspect_err = env.stores.inspect_path(&empty_path, None).unwrap_err();
    assert!(
        inspect_err.to_string().contains("recognizable settings"),
        "unexpected inspect error: {inspect_err}"
    );
    assert!(
        env.stores
            .import_from_path(&BackupImportRequest {
                path: empty_path,
                expected_digest: sha256_hex(empty_bytes),
                scope: BackupImportScope::All,
                mode: BackupImportMode::Replace,
                password: None,
            })
            .await
            .is_err()
    );

    // 2. Partial backup with only catalog (no providers field): succeeds, leaves providers
    // untouched, and reports providers_included = false.
    let partial_path = env.path("partial-catalog.json");
    let partial_bytes = br#"{"format":"cursor-byok-backup","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{"catalog":{"defaultContext":"800k"}}}"#;
    fs::write(&partial_path, partial_bytes).unwrap();
    let partial_inspected = env.stores.inspect_path(&partial_path, None).unwrap();
    assert_eq!(partial_inspected.status, BackupInspectStatus::Ready);
    let partial_imported = env
        .stores
        .import_from_path(&BackupImportRequest {
            path: partial_path,
            expected_digest: partial_inspected.content_digest,
            scope: BackupImportScope::All,
            mode: BackupImportMode::Replace,
            password: None,
        })
        .await
        .unwrap();
    assert!(!partial_imported.providers_included);
    assert_eq!(env.catalog.default_context(), ContextPreset::K800);
    assert!(
        env.providers
            .snapshot()
            .providers
            .iter()
            .any(|p| p.id == existing_id),
        "partial backup without providers section must not clear existing providers"
    );

    // 3. Explicit `providers: []` in Replace mode is valid and clears existing custom providers,
    // reporting providers_included = true.
    let clear_path = env.path("clear-providers.json");
    let clear_bytes = br#"{"format":"cursor-byok-backup","version":1,"exportedAt":"2026-01-01T00:00:00Z","includesSecrets":false,"payload":{"providers":[]}}"#;
    fs::write(&clear_path, clear_bytes).unwrap();
    let clear_inspected = env.stores.inspect_path(&clear_path, None).unwrap();
    let clear_imported = env
        .stores
        .import_from_path(&BackupImportRequest {
            path: clear_path,
            expected_digest: clear_inspected.content_digest,
            scope: BackupImportScope::All,
            mode: BackupImportMode::Replace,
            password: None,
        })
        .await
        .unwrap();
    assert!(clear_imported.providers_included);
    assert_eq!(clear_imported.custom_provider_count, 0);
    assert!(
        env.providers
            .snapshot()
            .providers
            .iter()
            .all(|p| p.kind != crate::providers::ProviderKind::Custom),
        "explicit providers: [] in Replace mode must clear custom providers"
    );
}

#[tokio::test]
async fn backup_export_and_import_reencrypt_keys_across_distinct_master_keys() {
    let src = TestEnv::new();
    let dst = TestEnv::new();
    let acme_id = seed_source(&src);

    let src_disk = fs::read_to_string(src.dir.path().join("providers.json")).unwrap();
    assert!(
        !src_disk.contains("sk-acme-secret-123456"),
        "source providers.json must never contain plaintext API keys"
    );
    assert!(
        src_disk.contains(crate::storage::credentials::ENCRYPTED_PREFIX),
        "source providers.json must encrypt API keys at rest"
    );

    let backup_path = src.path("portable-encrypted.json");
    let exported = src
        .stores
        .export_to_path(&BackupExportRequest {
            path: backup_path.clone(),
            include_secrets: true,
            password: Some("backup-passphrase-123".into()),
            app_version: "3.0.0".into(),
            client_state: sample_client_state(),
        })
        .unwrap();
    assert!(
        exported.encrypted,
        "backup envelope must be password-encrypted"
    );
    assert!(exported.includes_secrets, "backup must include secrets");

    let inspected = dst
        .stores
        .inspect_path(&backup_path, Some("backup-passphrase-123"))
        .unwrap();
    assert_eq!(inspected.status, BackupInspectStatus::Ready);

    dst.stores
        .import_from_path(&BackupImportRequest {
            path: backup_path,
            expected_digest: inspected.content_digest,
            scope: BackupImportScope::ProvidersOnly,
            mode: BackupImportMode::Replace,
            password: Some("backup-passphrase-123".into()),
        })
        .await
        .unwrap();

    let dst_disk = fs::read_to_string(dst.dir.path().join("providers.json")).unwrap();
    assert!(
        !dst_disk.contains("sk-acme-secret-123456"),
        "destination providers.json must never contain plaintext API keys"
    );
    assert!(
        dst_disk.contains(crate::storage::credentials::ENCRYPTED_PREFIX),
        "destination providers.json must re-encrypt imported API keys"
    );
    assert_ne!(
        fs::read(src.dir.path().join("credential.key")).unwrap(),
        fs::read(dst.dir.path().join("credential.key")).unwrap(),
        "source and destination stores must have distinct master keys"
    );

    // Reopen destination from disk to verify decryption with destination's own master key.
    let reopened = ProviderStore::at(dst.dir.path().join("providers.json")).unwrap();
    let endpoint = reopened.resolve_provider_endpoint(&acme_id).unwrap();
    assert_eq!(
        endpoint.secret, "sk-acme-secret-123456",
        "destination store must decrypt imported key using its own credential.key"
    );
}
